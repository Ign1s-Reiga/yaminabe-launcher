use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;

use log::warn;
use yaminabe_launcher_shared::error::Error;
use zip::ZipArchive;
use zip::read::ZipFile;

use super::backup::PackBackup;
use super::pack_files::{is_kept, relative_path, safe_destination, target_for};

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

    /// Write them into the instance over what is there, but nothing in `keep`.
    /// All else, such as the user's saves and own mods, stays. The settings that
    /// they replace go into `backup`.
    pub fn extract(
        &mut self,
        instance_path: &Path,
        keep: &[String],
        backup: Option<&PackBackup<'_>>,
    ) -> Result<(), Error> {
        for tree in self.trees {
            for i in 0..self.archive.len() {
                let mut entry = entry_at(self.archive, i)?;
                let name = entry.name().to_string();
                let Some(relative) = name.strip_prefix(tree) else { continue };
                if relative.is_empty() || is_kept(relative, keep) {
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
                    let (size, crc) = (entry.size(), entry.crc32());
                    backup.save(relative, |own| own.len() as u64 == size && crc32(own) == crc)?;
                }
                std::io::copy(&mut entry, &mut File::create(&dest)?)?;
            }
        }
        Ok(())
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(bytes);
    crc.sum()
}

fn entry_at<R: Read + Seek>(archive: &mut ZipArchive<R>, index: usize) -> Result<ZipFile<'_, R>, Error> {
    archive.by_index(index).map_err(|e| Error::Invalid(format!("reading zip entry at index {index}: {e}")))
}

/// Open a pack's zip.
pub fn open_zip(path: &Path) -> Result<ZipArchive<File>, Error> {
    let file = File::open(path).map_err(|e| Error::Invalid(format!("cannot open {}: {e}", path.display())))?;
    ZipArchive::new(file).map_err(|_| Error::Invalid(format!("{} is not a zip file", path.display())))
}
