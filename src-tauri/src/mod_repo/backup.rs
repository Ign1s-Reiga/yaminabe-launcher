use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use log::warn;
use serde::{Deserialize, Serialize};
use yaminabe_launcher_shared::datamodels::PackBackupInfo;
use yaminabe_launcher_shared::error::Error;

use super::pack_files::{path_key, relative_path, safe_destination, target_for};
use crate::commands::instance::LAUNCHER_DIR;
use crate::commands::launch::now_ms;
use crate::http_utils::sha1_hex;
use crate::json::{read_json, read_json_or_default, remove_file, write_file, write_json};

const RECORD_FILE: &str = "backup.json";

/// What an upgrade that did not finish has written. Beside the backup, as that
/// stays for as long as nothing was replaced.
const WRITTEN_FILE: &str = "pack-written.json";

/// The content of a file, as the pack names it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Checksum {
    Crc { size: u64, crc: u32 },
    /// Empty if the pack does not say.
    Sha1(String),
}

impl Checksum {
    fn matches(&self, bytes: &[u8]) -> bool {
        match self {
            Self::Crc { size, crc } => bytes.len() as u64 == *size && crc32(bytes) == *crc,
            Self::Sha1(sha1) => sha1_hex(bytes).eq_ignore_ascii_case(sha1),
        }
    }

    fn is_unknown(&self) -> bool {
        matches!(self, Self::Sha1(sha1) if sha1.is_empty())
    }
}

/// What was written to one path. 1.7.3 noted only the last content.
#[derive(Deserialize)]
#[serde(untagged)]
enum Noted {
    One(Checksum),
    All(Vec<Checksum>),
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(bytes);
    crc.sum()
}

/// The user's files that the last upgrade of a modpack put its own over, such as
/// changed settings. Those of one upgrade are kept, until a later one replaces
/// files. Mods, resource packs and the like are not among them.
pub struct PackBackup<'a> {
    instance: &'a Path,
    root: PathBuf,
    /// By [`path_key`], what the pack put or is about to put into the instance, in
    /// this upgrade and in those before that did not finish. Read once needed. All of
    /// it, as an upgrade that breaks off may not have come to its own file.
    written: Mutex<Option<BTreeMap<String, Vec<Checksum>>>>,
}

/// An upgrade that fails leaves the list to the next one.
impl Drop for PackBackup<'_> {
    fn drop(&mut self) {
        if let Ok(Some(written)) = self.written.get_mut()
            && let Err(e) = write_json(self.instance.join(LAUNCHER_DIR).join(WRITTEN_FILE), written)
        {
            warn!("cannot note what the modpack has written: {e}");
        }
    }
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
        Self { instance, root: instance.join(LAUNCHER_DIR).join("pack-backup"), written: Mutex::default() }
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

    fn read_written(&self) -> BTreeMap<String, Vec<Checksum>> {
        let noted = read_json_or_default::<BTreeMap<String, Noted>>(self.instance.join(LAUNCHER_DIR).join(WRITTEN_FILE));
        let noted = noted.unwrap_or_else(|e| {
            // Without the list the first file saved counts.
            warn!("cannot read what the modpack has written: {e}");
            BTreeMap::new()
        });
        let all = |noted| match noted {
            Noted::One(checksum) => vec![checksum],
            Noted::All(checksums) => checksums,
        };
        noted.into_iter().map(|(path, noted)| (path, all(noted))).collect()
    }

    /// Save the instance's file `relative` before the pack writes its own `content`
    /// there, unless that is the same or the file is one of the pack's already.
    pub fn save(&self, relative: &str, content: Checksum) -> Result<(), Error> {
        let Some(from) = safe_destination(self.instance, relative) else { return Ok(()) };
        let Some(path) = relative_path(self.instance, &from).filter(|path| target_for(path).is_none()) else {
            return Ok(());
        };
        let before = {
            let mut written = self.written.lock().unwrap();
            let written = written.get_or_insert_with(|| self.read_written());
            let of_path = written.entry(path_key(&path)).or_default();
            let before = of_path.clone();
            if !before.contains(&content) {
                of_path.push(content.clone());
            }
            before
        };
        if !from.is_file() {
            return Ok(());
        }
        let bytes = fs::read(&from)?;
        // Of unknown content, it can be the pack's, and the user's is saved already.
        if content.matches(&bytes) || before.iter().any(|before| before.is_unknown() || before.matches(&bytes)) {
            return Ok(());
        }
        // A damaged record is as good as none, and must not block every upgrade.
        // One put back holds the pack's files, so the user's need a new backup.
        if !self.record().is_ok_and(|record| record.is_some_and(|record| !record.finished && !record.restored)) {
            remove_dir(&self.root)?;
            self.write_record(&Record { saved_at: now_ms(), finished: false, restored: false })?;
        }
        // The first one saved is the user's. A later one is as well if it is known not
        // to be the pack's: they changed it after an upgrade that failed.
        let to = self.files().join(path);
        if before.is_empty() && to.try_exists()? { Ok(()) } else { write_file(to, &bytes) }
    }

    /// Note that the upgrade is done, so that the next one starts a new backup.
    pub fn finish(&self) -> Result<(), Error> {
        remove_file(&self.instance.join(LAUNCHER_DIR).join(WRITTEN_FILE))?;
        // A damaged record is as good as none, as in `save`.
        match self.record() {
            Ok(Some(record)) if !record.finished => self.write_record(&Record { finished: true, ..record }),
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
        let mut written = self.read_written();
        for path in files_in(&files)? {
            // The instance's folder can be shared or copied, so its files are not trusted.
            let Some(to) = safe_destination(self.instance, &path) else {
                return Err(Error::Invalid(format!("the saved settings hold the path '{path}'")));
            };
            // Already there after a swap that failed halfway and is tried again.
            let aside = replaced.join(&path);
            if to.is_file() && !aside.try_exists()? {
                write_file(&aside, &fs::read(&to)?)?;
            }
            // Files of unknown content count as the pack's, which those put back are
            // not. So from now on only the content that they replace does.
            if let Some(contents) = written.get_mut(&path_key(&path))
                && contents.iter().any(Checksum::is_unknown)
            {
                contents.retain(|content| !content.is_unknown());
                if aside.try_exists()? {
                    contents.push(Checksum::Sha1(sha1_hex(&fs::read(&aside)?)));
                }
            }
            write_file(to, &fs::read(files.join(&path))?)?;
        }
        remove_dir(&files)?;
        if replaced.try_exists()? {
            crate::json::replace_file(&replaced, &files)?;
        }
        if !written.is_empty() {
            write_json(self.instance.join(LAUNCHER_DIR).join(WRITTEN_FILE), &written)?;
        }
        self.write_record(&Record { restored: !record.restored, ..record })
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
            let backup = PackBackup::of(&self.0);
            for (path, text) in files {
                backup.save(path, Checksum::Sha1(sha1_hex(text.as_bytes()))).unwrap();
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

    #[test]
    fn what_the_user_changed_after_a_failed_upgrade_is_saved_too() {
        let instance = Instance::new("changed-after");
        instance.write("config/a.toml", "mine");
        instance.write("config/b.toml", "mine");
        instance.upgrade(&[("config/a.toml", "half"), ("config/b.toml", "half"), ("config/new.toml", "half")]);
        instance.write("config/a.toml", "mine, newer");
        instance.upgrade(&[("config/a.toml", "pack"), ("config/b.toml", "pack"), ("config/new.toml", "pack")]);
        let backup = PackBackup::of(&instance.0);
        backup.finish().unwrap();
        assert_eq!(instance.saved(), ["config/a.toml", "config/b.toml"], "not what only the pack wrote");
        backup.swap().unwrap();
        assert_eq!([instance.read("config/a.toml"), instance.read("config/b.toml")], ["mine, newer", "mine"]);
    }

    #[test]
    fn a_file_that_the_pack_holds_twice_is_not_taken_for_the_users() {
        let instance = Instance::new("twice");
        let backup = PackBackup::of(&instance.0);
        instance.write("config/a.toml", "mine");
        instance.upgrade(&[("config/a.toml", "pack")]);
        backup.finish().unwrap();
        instance.upgrade(&[("config/new.toml", "one"), ("config/new.toml", "two")]);
        backup.finish().unwrap();
        assert_eq!(instance.saved(), ["config/a.toml"], "the backup before stays");
    }

    #[test]
    fn upgrades_that_broke_off_before_their_own_file_do_not_replace_the_users() {
        let instance = Instance::new("broke-off");
        let backup = PackBackup::of(&instance.0);
        instance.write("config/a.toml", "mine");
        instance.upgrade(&[("config/a.toml", "version A")]);
        PackBackup::of(&instance.0).save("config/a.toml", Checksum::Sha1(sha1_hex(b"version B"))).unwrap();
        instance.upgrade(&[("config/a.toml", "version B")]);
        backup.finish().unwrap();
        backup.swap().unwrap();
        assert_eq!(instance.read("config/a.toml"), "mine");
    }

    #[test]
    fn a_file_whose_content_the_pack_does_not_name_is_not_taken_for_the_users() {
        let instance = Instance::new("unnamed");
        let backup = PackBackup::of(&instance.0);
        instance.write("config/a.toml", "mine");
        for _ in 0..2 {
            for (path, text) in [("config/a.toml", "listed"), ("config/new.toml", "listed")] {
                PackBackup::of(&instance.0).save(path, Checksum::Sha1(String::new())).unwrap();
                instance.write(path, text);
            }
        }
        instance.upgrade(&[("config/a.toml", "from the zip")]);
        backup.finish().unwrap();
        assert_eq!(instance.saved(), ["config/a.toml"]);
        backup.swap().unwrap();
        assert_eq!(instance.read("config/a.toml"), "mine");
    }

    #[test]
    fn a_file_put_back_after_a_failed_upgrade_is_saved_again() {
        let instance = Instance::new("put-back");
        let upgrade = || {
            PackBackup::of(&instance.0).save("config/a.toml", Checksum::Sha1(String::new())).unwrap();
            instance.write("config/a.toml", "listed");
        };
        instance.write("config/a.toml", "mine");
        upgrade();
        PackBackup::of(&instance.0).swap().unwrap();
        assert_eq!(instance.read("config/a.toml"), "mine");
        upgrade();
        PackBackup::of(&instance.0).swap().unwrap();
        assert_eq!(instance.read("config/a.toml"), "mine");
    }

    #[test]
    fn putting_files_back_and_undoing_it_does_not_lose_them_at_the_next_try() {
        let instance = Instance::new("undone");
        let backup = PackBackup::of(&instance.0);
        for path in ["config/a.toml", "config/b.toml", "config/c.toml"] {
            instance.write(path, "mine");
        }
        // The pack does not name the content of the first, and fails before the last.
        let listed = || {
            PackBackup::of(&instance.0).save("config/a.toml", Checksum::Sha1(String::new())).unwrap();
            instance.write("config/a.toml", "listed");
        };
        listed();
        instance.upgrade(&[("config/b.toml", "pack")]);
        backup.swap().unwrap();
        backup.swap().unwrap();
        assert_eq!([instance.read("config/a.toml"), instance.read("config/b.toml")], ["listed", "pack"]);

        listed();
        instance.upgrade(&[("config/b.toml", "pack"), ("config/c.toml", "pack")]);
        backup.finish().unwrap();
        assert_eq!(instance.saved().len(), 3);
        backup.swap().unwrap();
        for path in ["config/a.toml", "config/b.toml", "config/c.toml"] {
            assert_eq!(instance.read(path), "mine", "{path}");
        }
    }

    #[test]
    fn what_a_failed_upgrade_of_1_7_3_has_written_is_known() {
        let instance = Instance::new("older-note");
        instance.write("config/a.toml", "mine");
        instance.upgrade(&[("config/a.toml", "half"), ("config/new.toml", "half")]);
        let half = sha1_hex(b"half");
        let note = format!(r#"{{"config/a.toml":{{"Sha1":"{half}"}},"config/new.toml":{{"Sha1":"{half}"}}}}"#);
        instance.write(".launcher/pack-written.json", &note);
        instance.write("config/a.toml", "mine, newer");
        instance.upgrade(&[("config/a.toml", "pack"), ("config/new.toml", "pack")]);
        assert_eq!(instance.saved(), ["config/a.toml"], "not what only the pack wrote");
        PackBackup::of(&instance.0).swap().unwrap();
        assert_eq!(instance.read("config/a.toml"), "mine, newer");
    }

    #[test]
    fn a_damaged_record_does_not_fail_an_upgrade() {
        let instance = Instance::new("damaged");
        instance.write(".launcher/pack-backup/backup.json", "cut o");
        PackBackup::of(&instance.0).finish().unwrap();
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
