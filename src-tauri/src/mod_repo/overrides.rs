use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::Path;

use log::warn;
use yaminabe_launcher_shared::error::Error;
use zip::ZipArchive;
use zip::read::ZipFile;

use super::backup::{Checksum, PackBackup};
use super::pack_files::{Keep, path_key, relative_path, safe_destination, target_for};
use crate::json::write_file;

/// The largest packs hold a few GB in some ten thousand files.
const MAX_UNPACKED: u64 = 16 << 30;
const MAX_ENTRIES: usize = 500_000;

/// The files that a pack's zip holds itself, to be put over the instance's own.
pub struct Overrides<'a, R> {
    archive: &'a mut ZipArchive<R>,
    /// The folders of the zip that hold them, each ending in `/`. A later one
    /// wins where two have the same file.
    trees: &'a [&'a str],
}

impl<'a, R: Read + Seek> Overrides<'a, R> {
    pub fn new(archive: &'a mut ZipArchive<R>, trees: &'a [&'a str]) -> Self {
        Self { archive, trees }
    }

    /// The paths they would write into a directory the pack owns.
    ///
    /// An upgrade needs these before it deletes anything: a file the new version
    /// ships as an override is not a file it dropped, and one the old version
    /// shipped that way can only be removed if it was recorded.
    ///
    /// Only what [`target_for`] knows is recorded. A pack may ship a world or a
    /// config, but once the user plays or edits it, it is theirs, and a later
    /// version that stops shipping it must not delete it.
    pub fn paths(&mut self, instance_path: &Path) -> Result<Vec<String>, Error> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut paths: Vec<String> = Vec::new();
        for i in 0..self.archive.len() {
            let name = entry_at(self.archive, i)?.name().to_string();
            if name.ends_with('/') {
                continue;
            }
            // One walk for every tree: a file shipped in each is still one file.
            let relative = self.trees.iter().find_map(|tree| name.strip_prefix(tree));
            let path = relative
                .filter(|relative| target_for(relative).is_some())
                .and_then(|relative| safe_destination(instance_path, relative))
                .and_then(|dest| relative_path(instance_path, &dest));
            paths.extend(path.filter(|path| seen.insert(path.clone())));
        }
        Ok(paths)
    }

    /// Write them into the instance over what is there, but nothing that is to `keep`.
    /// All else, such as the user's saves and own mods, stays. The settings that
    /// they replace go into `backup`. `downloaded` are the pack's files that were
    /// downloaded just before, which are not the user's although they are there.
    pub fn extract(
        &mut self,
        instance_path: &Path,
        keep: Keep<'_>,
        backup: Option<&PackBackup<'_>>,
        downloaded: &[String],
    ) -> Result<(), Error> {
        self.check_size()?;
        // New files that a later tree may still replace, although they are there by then.
        let mut added: HashSet<String> = downloaded.iter().map(|path| path_key(path)).collect();
        for tree in self.trees {
            for i in 0..self.archive.len() {
                let mut entry = entry_at(self.archive, i)?;
                let name = entry.name().to_string();
                let Some(relative) = name.strip_prefix(tree) else { continue };
                let is_new = keep.is_new(instance_path, relative);
                let was_added = added.contains(&path_key(relative));
                if relative.is_empty() || (keep.holds(instance_path, relative) && !was_added) {
                    continue;
                }
                // The names come from an untrusted zip: refuse one that leads out
                // of the instance or into the launcher's own folder.
                let Some(dest) = safe_destination(instance_path, relative) else {
                    warn!("skipping override with an unusable path: {name}");
                    continue;
                };
                if name.ends_with('/') {
                    std::fs::create_dir_all(&dest)?;
                    continue;
                }
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                if let Some(backup) = backup {
                    backup.save(relative, Checksum::Crc { size: entry.size(), crc: entry.crc32() })?;
                }
                if is_new || was_added {
                    // At once, as half a file would count as the user's at the next try.
                    let mut content = Vec::new();
                    copy_whole(&mut entry, &mut content)?;
                    write_file(dest, &content)?;
                    added.insert(path_key(relative));
                } else {
                    copy_whole(&mut entry, &mut File::create(&dest)?)?;
                }
            }
        }
        Ok(())
    }

    /// Refuse a small zip that unpacks to so much that it fills the disk.
    fn check_size(&mut self) -> Result<(), Error> {
        let mut total: u64 = 0;
        for i in 0..self.archive.len() {
            total = total.saturating_add(entry_at(self.archive, i)?.size());
        }
        if total > MAX_UNPACKED || self.archive.len() > MAX_ENTRIES {
            return Err(Error::Invalid("the modpack unpacks to far more than any real one".into()));
        }
        Ok(())
    }
}

/// Copy all of `entry`, but no more than the size that the zip gives for it, which
/// [`Overrides::check_size`] went by.
fn copy_whole<R: Read>(entry: &mut ZipFile<'_, R>, to: &mut impl Write) -> Result<(), Error> {
    let size = entry.size();
    if std::io::copy(&mut entry.take(size + 1), to)? > size {
        return Err(Error::Invalid(format!("'{}' in the modpack is larger than it says", entry.name())));
    }
    Ok(())
}

fn entry_at<R: Read + Seek>(archive: &mut ZipArchive<R>, index: usize) -> Result<ZipFile<'_, R>, Error> {
    archive.by_index(index).map_err(|e| Error::Invalid(format!("reading zip entry at index {index}: {e}")))
}

/// Open a pack's zip.
pub fn open_zip(path: &Path) -> Result<ZipArchive<File>, Error> {
    let file = File::open(path).map_err(|e| Error::Invalid(format!("cannot open {}: {e}", path.display())))?;
    ZipArchive::new(file).map_err(|_| Error::Invalid(format!("{} is not a zip file", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use zip::write::SimpleFileOptions;

    #[test]
    fn a_zip_that_unpacks_to_too_much_or_lies_about_it_is_refused() {
        let zip_of = |size: u32| {
            let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
            for name in ["overrides/a", "overrides/b", "overrides/c", "overrides/d", "overrides/e"] {
                zip.start_file(name, SimpleFileOptions::default()).unwrap();
                zip.write_all(&[7; 1000]).unwrap();
            }
            let mut bytes = zip.finish().unwrap().into_inner();
            // The unpacked size, 24 bytes into each entry of the zip's list.
            let entries: Vec<usize> = (0..bytes.len() - 4).filter(|i| bytes[*i..].starts_with(b"PK\x01\x02")).collect();
            for at in entries {
                bytes[at + 24..at + 28].copy_from_slice(&size.to_le_bytes());
            }
            ZipArchive::new(Cursor::new(bytes)).unwrap()
        };
        let dir = std::env::temp_dir().join(format!("yaminabe-overrides-size-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let extract = |size: u32| {
            Overrides::new(&mut zip_of(size), &["overrides/"]).extract(&dir, Keep { all: &[], present: &[] }, None, &[])
        };
        assert!(extract(u32::MAX - 1).unwrap_err().to_string().contains("far more"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert!(extract(10).unwrap_err().to_string().contains("larger than it says"));
        extract(1000).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_new_files_go_into_the_folders_that_each_computer_has_its_own_of() {
        let dir = std::env::temp_dir().join(format!("yaminabe-overrides-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(dir.join("config")).unwrap();
        for path in ["config/a.toml", "options.txt"] {
            std::fs::write(dir.join(path), "mine").unwrap();
        }
        std::fs::write(dir.join("config/listed.toml"), "stock").unwrap();
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (path, text) in [
            ("overrides/config/a.toml", "pack"),
            ("overrides/config/new.toml", "both"),
            ("overrides/config/listed.toml", "patched"),
            ("overrides/options.txt", "pack"),
            ("overrides/saves/World/level.dat", "pack"),
            ("overrides/kubejs/a.js", "pack"),
            ("client-overrides/config/new.toml", "client"),
        ] {
            zip.start_file(path, SimpleFileOptions::default()).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        let mut archive = ZipArchive::new(zip.finish().unwrap()).unwrap();
        let (all, present) = (["saves".to_string()], ["config", "options.txt"].map(String::from));
        let keep = Keep { all: &all, present: &present };
        Overrides::new(&mut archive, &["overrides/", "client-overrides/"]).extract(&dir, keep, None, &["config/listed.toml".to_string()]).unwrap();

        let read = |path: &str| std::fs::read_to_string(dir.join(path)).unwrap_or_default();
        assert_eq!([read("config/a.toml"), read("options.txt")], ["mine", "mine"]);
        assert_eq!([read("config/new.toml"), read("kubejs/a.js")], ["client", "pack"]);
        assert_eq!(read("config/listed.toml"), "patched");
        assert!(!dir.join("saves").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
