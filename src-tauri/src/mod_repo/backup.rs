use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use yaminabe_launcher_shared::datamodels::PackBackupInfo;
use yaminabe_launcher_shared::error::Error;

use super::pack_files::{relative_path, safe_destination, target_for};
use crate::commands::instance::LAUNCHER_DIR;
use crate::commands::launch::now_ms;
use crate::json::{read_json, write_file, write_json};

const RECORD_FILE: &str = "backup.json";

/// The user's files that the last upgrade of a modpack put its own over, such as
/// changed settings. Those of one upgrade are kept, until a later one replaces
/// files. Mods, resource packs and the like are not among them.
pub struct PackBackup<'a> {
    instance: &'a Path,
    root: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct Record {
    saved_at: i64,
    /// Whether its upgrade is done. One that failed adds to it when tried again,
    /// as by then the instance holds a part of the pack's files.
    finished: bool,
    /// Whether the user's files are back in place, and the pack's are here instead.
    restored: bool,
}

impl<'a> PackBackup<'a> {
    pub fn of(instance: &'a Path) -> Self {
        Self { instance, root: instance.join(LAUNCHER_DIR).join("pack-backup") }
    }

    fn files(&self) -> PathBuf {
        self.root.join("files")
    }

    fn record(&self) -> Result<Option<Record>, Error> {
        let path = self.root.join(RECORD_FILE);
        if path.try_exists()? { read_json(path).map(Some) } else { Ok(None) }
    }

    fn write_record(&self, record: &Record) -> Result<(), Error> {
        write_json(self.root.join(RECORD_FILE), record)
    }

    /// Save the instance's file `relative` before the pack writes its own there,
    /// unless `is_same` says that this has the same content.
    pub fn save(&self, relative: &str, is_same: impl FnOnce(&[u8]) -> bool) -> Result<(), Error> {
        let Some(from) = safe_destination(self.instance, relative).filter(|from| from.is_file()) else { return Ok(()) };
        let Some(path) = relative_path(self.instance, &from).filter(|path| target_for(path).is_none()) else {
            return Ok(());
        };
        let bytes = fs::read(&from)?;
        if is_same(&bytes) {
            return Ok(());
        }
        // A damaged record is as good as none, and must not block every upgrade.
        if !self.record().is_ok_and(|record| record.is_some_and(|record| !record.finished)) {
            remove_dir(&self.root)?;
            self.write_record(&Record { saved_at: now_ms(), finished: false, restored: false })?;
        }
        // The first one saved is the user's. Later it can be one of the pack's.
        let to = self.files().join(path);
        if to.try_exists()? { Ok(()) } else { write_file(to, &bytes) }
    }

    /// Note that the upgrade is done, so that the next one starts a new backup.
    pub fn finish(&self) -> Result<(), Error> {
        match self.record()? {
            Some(record) if !record.finished => self.write_record(&Record { finished: true, ..record }),
            _ => Ok(()),
        }
    }

    /// The backup, if there is one.
    pub fn info(&self) -> Result<Option<PackBackupInfo>, Error> {
        let Some(Record { saved_at, restored, .. }) = self.record()? else { return Ok(None) };
        let files = files_in(&self.files())?;
        Ok((!files.is_empty()).then_some(PackBackupInfo { saved_at, restored, files }))
    }

    /// Put the saved files back, and keep those that they replace in their place, so
    /// that doing it again undoes it.
    pub fn swap(&self) -> Result<(), Error> {
        let Some(record) = self.record()? else {
            return Err(Error::Invalid("there are no saved settings".to_string()));
        };
        let (files, replaced) = (self.files(), self.root.join("replaced"));
        for path in files_in(&files)? {
            // The instance's folder can be shared or copied, so its files are not trusted.
            let Some(to) = safe_destination(self.instance, &path) else {
                return Err(Error::Invalid(format!("the saved settings hold the path '{path}'")));
            };
            // Already there after a swap that failed halfway and is tried again.
            let aside = replaced.join(&path);
            if to.is_file() && !aside.try_exists()? {
                write_file(aside, &fs::read(&to)?)?;
            }
            write_file(to, &fs::read(files.join(&path))?)?;
        }
        remove_dir(&files)?;
        if replaced.try_exists()? {
            crate::json::replace_file(&replaced, &files)?;
        }
        // Also of an upgrade that failed: when that is tried again, the files here
        // are no longer the user's, so it needs a new backup.
        self.write_record(&Record { finished: true, restored: !record.restored, ..record })
    }
}

/// The paths of all files below `dir`, relative to it, in order.
fn files_in(dir: &Path) -> Result<Vec<String>, Error> {
    let (mut found, mut folders) = (Vec::new(), vec![dir.to_path_buf()]);
    while let Some(folder) = folders.pop() {
        let entries = match fs::read_dir(&folder) {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() {
                found.extend(relative_path(dir, &entry.path()));
            }
        }
    }
    found.sort();
    Ok(found)
}

fn remove_dir(path: &Path) -> Result<(), Error> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Instance(PathBuf);

    impl Instance {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("yaminabe-pack-backup-{name}-{}", std::process::id()));
            fs::remove_dir_all(&dir).ok();
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, path: &str, text: &str) {
            write_file(self.0.join(path), text.as_bytes()).unwrap();
        }

        fn read(&self, path: &str) -> String {
            fs::read_to_string(self.0.join(path)).unwrap()
        }

        /// What an upgrade does with each of the pack's files.
        fn upgrade(&self, files: &[(&str, &str)]) {
            for (path, text) in files {
                PackBackup::of(&self.0).save(path, |own| own == text.as_bytes()).unwrap();
                self.write(path, text);
            }
        }

        fn saved(&self) -> Vec<String> {
            PackBackup::of(&self.0).info().unwrap().map(|info| info.files).unwrap_or_default()
        }
    }

    impl Drop for Instance {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn settings_that_an_upgrade_replaced_can_be_put_back_and_that_undone() {
        let instance = Instance::new("swap");
        let backup = PackBackup::of(&instance.0);
        instance.write("config/a.toml", "mine");
        instance.write("config/same.toml", "same");
        instance.write("mods/a.jar", "old");
        instance.upgrade(&[("config/a.toml", "pack"), ("config/same.toml", "same"), ("config/new.toml", "pack"), ("mods/a.jar", "new")]);
        backup.finish().unwrap();
        assert_eq!(instance.saved(), ["config/a.toml"], "only what was replaced, and no mods");

        backup.swap().unwrap();
        assert_eq!(instance.read("config/a.toml"), "mine");
        assert_eq!(instance.read("mods/a.jar"), "new");
        assert!(backup.info().unwrap().unwrap().restored);
        backup.swap().unwrap();
        assert_eq!(instance.read("config/a.toml"), "pack");
        assert!(!backup.info().unwrap().unwrap().restored);
    }

    #[test]
    fn an_upgrade_tried_again_keeps_the_first_files_and_the_next_one_starts_anew() {
        let instance = Instance::new("retry");
        let backup = PackBackup::of(&instance.0);
        instance.write("config/a.toml", "mine");
        instance.write("options.txt", "mine");
        instance.upgrade(&[("config/a.toml", "half")]);
        instance.upgrade(&[("config/a.toml", "pack"), ("options.txt", "pack")]);
        backup.finish().unwrap();
        assert_eq!(instance.saved(), ["config/a.toml", "options.txt"]);
        backup.swap().unwrap();
        assert_eq!([instance.read("config/a.toml"), instance.read("options.txt")], ["mine", "mine"]);

        // One that replaces nothing leaves the backup alone.
        instance.upgrade(&[("options.txt", "mine")]);
        backup.finish().unwrap();
        assert_eq!(instance.saved().len(), 2);
        instance.upgrade(&[("options.txt", "newer")]);
        backup.finish().unwrap();
        assert_eq!(instance.saved(), ["options.txt"], "one version only");
        backup.swap().unwrap();
        assert_eq!(instance.read("options.txt"), "mine");
    }

    /// As when a program has one of the files open.
    #[test]
    fn a_swap_that_failed_halfway_can_be_tried_again() {
        let instance = Instance::new("halfway");
        let backup = PackBackup::of(&instance.0);
        instance.write("config/a.toml", "mine");
        instance.write("config/b.toml", "mine");
        instance.upgrade(&[("config/a.toml", "pack"), ("config/b.toml", "pack")]);
        backup.finish().unwrap();
        fs::remove_file(instance.0.join("config/b.toml")).unwrap();
        fs::create_dir(instance.0.join("config/b.toml")).unwrap();
        assert!(backup.swap().is_err());

        fs::remove_dir(instance.0.join("config/b.toml")).unwrap();
        instance.write("config/b.toml", "pack");
        backup.swap().unwrap();
        assert_eq!([instance.read("config/a.toml"), instance.read("config/b.toml")], ["mine", "mine"]);
        backup.swap().unwrap();
        assert_eq!([instance.read("config/a.toml"), instance.read("config/b.toml")], ["pack", "pack"]);
    }
}
