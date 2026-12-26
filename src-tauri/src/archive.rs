use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, Write};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use sha1::{Digest, Sha1};
use tar::{Builder, EntryType, Header};
use yaminabe_launcher_shared::error::Error;
use crate::commands::instance::LAUNCHER_DIR;

/// What identifies an archive file, to tell whether it arrived whole.
#[derive(Debug, Clone, PartialEq)]
pub struct Archive {
    pub size: u64,
    pub sha1: String,
}

/// Whether `name` is one file or folder of its parent, under the same name on
/// every system. Windows drops dots and spaces at the end, has some characters
/// forbidden, and takes names such as `NUL`, also `nul.txt`, for devices.
pub fn is_plain_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_lowercase();
    let is_device = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || stem.strip_prefix("com").or(stem.strip_prefix("lpt")).is_some_and(|n| matches!(n.as_bytes(), [b'1'..=b'9']));
    !name.is_empty()
        && !name.ends_with(['.', ' '])
        && !name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        && !name.contains(|c: char| c.is_ascii_control())
        && !is_device
}

fn check_plain_name(name: &str) -> Result<(), Error> {
    if is_plain_name(name) { Ok(()) } else { Err(Error::Invalid(format!("the name '{name}' does not work on every system, so it cannot be archived. Rename it"))) }
}

/// Whether a file of `.launcher/` describes the instance. Everything else there,
/// such as the running and install markers, belongs to one computer.
pub fn is_instance_record(name: &str) -> bool {
    matches!(name, "instance.json" | "modlist.json" | "pack_files.json" | "untracked_files.json")
        || name.starts_with("icon.")
}

/// Pack the file or folder `name` of `instance_dir` into a new `.tar.gz` at `to`.
/// Of `.launcher/` only what describes the instance is packed. A link inside is
/// an error rather than left out, so that nothing is missing unnoticed.
pub fn pack(instance_dir: &Path, name: &str, to: &Path) -> Result<Archive, Error> {
    check_plain_name(name)?;
    let out = Hashing::new(File::create_new(to)?);
    let packed = pack_into(instance_dir, name, out);
    if packed.is_err() {
        fs::remove_file(to).ok();
    }
    packed
}

fn pack_into(instance_dir: &Path, name: &str, out: Hashing<File>) -> Result<Archive, Error> {
    // Worlds and mods are compressed already, so a higher level only costs time.
    let mut builder = Builder::new(GzEncoder::new(out, Compression::fast()));
    append(&mut builder, &instance_dir.join(name), name)?;
    let out = builder.into_inner()?.finish()?;
    out.inner.sync_all()?;
    Ok(out.archive())
}

fn append<W: Write>(builder: &mut Builder<W>, path: &Path, name: &str) -> Result<(), Error> {
    let meta = fs::symlink_metadata(path)?;
    let mut header = Header::new_gnu();
    header.set_mtime(meta.modified()?.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs());
    if meta.is_dir() {
        header.set_entry_type(EntryType::Directory);
        header.set_mode(0o755);
        header.set_size(0);
        builder.append_data(&mut header, name, io::empty())?;
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let child = entry.file_name();
            let child = child.to_str().ok_or_else(|| Error::Invalid(format!("the file name {child:?} is not text")))?;
            check_plain_name(child)?;
            if name != LAUNCHER_DIR || is_instance_record(child) {
                append(builder, &entry.path(), &format!("{name}/{child}"))?;
            }
        }
        return Ok(());
    }
    if !meta.is_file() {
        return Err(Error::Unsupported(format!("'{name}' is a link, which cannot be archived.")));
    }
    let mut file = File::open(path)?;
    let before = file.metadata()?;
    header.set_entry_type(EntryType::Regular);
    header.set_mode(0o644);
    header.set_size(before.len());
    // The header has promised this size, so a file that grows is cut off here
    // and one that shrinks leaves the archive broken. Both are caught below.
    builder.append_data(&mut header, name, (&mut file).take(before.len()))?;
    let after = file.metadata()?;
    if file.stream_position()? != before.len() || after.len() != before.len() || after.modified()? != before.modified()? {
        return Err(Error::Busy(format!("'{name}' changed while it was being archived.")));
    }
    Ok(())
}

/// Unpack the archive of `name` into the new folder `to`, giving `to/<name>`.
/// The archive comes from a cloud folder, so it must be the `expected` one and
/// may hold only files and folders under `name`. A failure leaves nothing.
pub fn unpack(from: &Path, name: &str, expected: &Archive, to: &Path) -> Result<(), Error> {
    check_plain_name(name)?;
    let mut file = File::open(from)?;
    let mut hashing = Hashing::new(io::sink());
    io::copy(&mut file, &mut hashing)?;
    let actual = hashing.archive();
    if actual != *expected {
        return Err(Error::ChecksumMismatch {
            resource: from.display().to_string(),
            sha1: expected.sha1.clone(),
            hex: actual.sha1,
        });
    }
    file.rewind()?;
    fs::create_dir(to)?;
    let unpacked = unpack_into(file, name, to);
    if unpacked.is_err() {
        fs::remove_dir_all(to).ok();
    }
    unpacked
}

fn unpack_into(file: File, name: &str, to: &Path) -> Result<(), Error> {
    let mut archive = tar::Archive::new(GzDecoder::new(BufReader::new(file)));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let parts: Vec<&str> = path.trim_end_matches('/').split('/').collect();
        if parts[0] != name || !parts.iter().all(|part| is_plain_name(part)) {
            return Err(Error::Invalid(format!("the archive of '{name}' holds the path '{path}'")));
        }
        let target = parts.iter().fold(to.to_path_buf(), |target, part| target.join(part));
        match entry.header().entry_type() {
            EntryType::Directory => fs::create_dir(&target)?,
            EntryType::Regular => {
                let mut out = File::create_new(&target)?;
                io::copy(&mut entry, &mut out)?;
                if let Some(time) = modified(entry.header()) {
                    out.set_modified(time)?;
                }
            }
            _ => return Err(Error::Invalid(format!("the archive of '{name}' holds a link or special file, '{path}'"))),
        }
    }
    // The archive's own checksum is only compared at its very end.
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
    if fs::exists(to.join(name))? {
        Ok(())
    } else {
        Err(Error::Invalid(format!("the archive of '{name}' is empty")))
    }
}

fn modified(header: &Header) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_secs(header.mtime().ok()?))
}

/// Passes on what is written, counting and hashing it.
struct Hashing<W> {
    inner: W,
    sha1: Sha1,
    size: u64,
}

impl<W> Hashing<W> {
    fn new(inner: W) -> Self {
        Hashing { inner, sha1: Sha1::new(), size: 0 }
    }

    fn archive(self) -> Archive {
        Archive { size: self.size, sha1: self.sha1.finalize().iter().map(|b| format!("{b:02x}")).collect() }
    }
}

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.sha1.update(&buf[..written]);
        self.size += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("yaminabe-archive-{name}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: PathBuf, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    /// An archive of single entries, as somebody else could have made it.
    fn foreign(dir: &Path, entries: &[(&str, EntryType)]) -> (PathBuf, Archive) {
        let path = dir.join("foreign.tar.gz");
        fs::remove_file(&path).ok();
        let mut builder = Builder::new(GzEncoder::new(Hashing::new(File::create(&path).unwrap()), Compression::fast()));
        for (name, kind) in entries {
            let mut header = Header::new_gnu();
            // Written raw, as the crate itself refuses to write a bad path.
            header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            header.set_entry_type(*kind);
            header.set_size(0);
            header.set_mtime(0);
            header.set_cksum();
            builder.append(&header, io::empty()).unwrap();
        }
        (path, builder.into_inner().unwrap().finish().unwrap().archive())
    }

    #[test]
    fn a_folder_comes_back_as_it_was() {
        let dir = temp_dir("round-trip");
        let long = format!("saves/World 世界/{}/{}.dat", "d".repeat(90), "f".repeat(90));
        let big: Vec<u8> = (0..300_000u32).flat_map(u32::to_le_bytes).collect();
        write(dir.join("saves/World 世界/level.dat"), b"level");
        write(dir.join("saves/World 世界/region/r.0.0.mca"), &big);
        write(dir.join("saves/World 世界/empty.txt"), b"");
        write(dir.join(&long), b"long");
        fs::create_dir_all(dir.join("saves/World 世界/playerdata")).unwrap();
        let old = UNIX_EPOCH + Duration::from_secs(1_500_000_000);
        File::options().write(true).open(dir.join("saves/World 世界/level.dat")).unwrap().set_modified(old).unwrap();

        let archive = pack(&dir, "saves", &dir.join("a.tar.gz")).unwrap();
        assert_eq!(archive.size, fs::metadata(dir.join("a.tar.gz")).unwrap().len());
        assert_eq!(archive.sha1, crate::http_utils::sha1_hex(&fs::read(dir.join("a.tar.gz")).unwrap()));
        unpack(&dir.join("a.tar.gz"), "saves", &archive, &dir.join("out")).unwrap();

        let world = dir.join("out/saves/World 世界");
        assert_eq!(fs::read(world.join("level.dat")).unwrap(), b"level");
        assert_eq!(fs::metadata(world.join("level.dat")).unwrap().modified().unwrap(), old);
        assert_eq!(fs::read(world.join("region/r.0.0.mca")).unwrap(), big);
        assert_eq!(fs::read(world.join("empty.txt")).unwrap(), b"");
        assert_eq!(fs::read(dir.join("out").join(&long)).unwrap(), b"long");
        assert!(world.join("playerdata").is_dir());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_single_file_is_packed_too() {
        let dir = temp_dir("file");
        write(dir.join("options.txt"), b"fov:1");
        let archive = pack(&dir, "options.txt", &dir.join("a.tar.gz")).unwrap();
        unpack(&dir.join("a.tar.gz"), "options.txt", &archive, &dir.join("out")).unwrap();
        assert_eq!(fs::read(dir.join("out/options.txt")).unwrap(), b"fov:1");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_launcher_folder_leaves_out_what_belongs_to_one_computer() {
        let dir = temp_dir("launcher");
        for file in ["instance.json", "modlist.json", "icon.png", "running-DESKTOP.json", "installing", "sync.json"] {
            write(dir.join(".launcher").join(file), b"x");
        }
        let archive = pack(&dir, ".launcher", &dir.join("a.tar.gz")).unwrap();
        unpack(&dir.join("a.tar.gz"), ".launcher", &archive, &dir.join("out")).unwrap();
        let mut files: Vec<String> = fs::read_dir(dir.join("out/.launcher"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        files.sort();
        assert_eq!(files, ["icon.png", "instance.json", "modlist.json"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_launcher_folder_itself_is_filtered() {
        let dir = temp_dir("short-name");
        write(dir.join("launch~1/data.txt"), b"x");
        let archive = pack(&dir, "launch~1", &dir.join("a.tar.gz")).unwrap();
        unpack(&dir.join("a.tar.gz"), "launch~1", &archive, &dir.join("out")).unwrap();
        assert_eq!(fs::read(dir.join("out/launch~1/data.txt")).unwrap(), b"x");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_name_that_windows_changes_is_refused() {
        for bad in ["", ".", "..", "My World.", "My World ", "a?", "a*b", "a\"b", "a\nb", "NUL", "nul.txt", "Com1", "lpt9.log"] {
            assert!(!is_plain_name(bad), "{bad:?}");
        }
        for good in ["My World", ".cache", "a..b", "World 世界", "console.txt", "com10", "auxiliary", "nulls.json"] {
            assert!(is_plain_name(good), "{good:?}");
        }
    }

    #[test]
    fn a_path_out_of_the_folder_is_refused() {
        let dir = temp_dir("escape");
        for path in ["../evil", "saves/../../evil", "/evil", "C:/evil", "saves/a:b", "saves\\..\\..\\evil", "mods/evil", "saves//evil"] {
            let (file, archive) = foreign(&dir, &[("saves", EntryType::Directory), (path, EntryType::Regular)]);
            let refused = unpack(&file, "saves", &archive, &dir.join("out"));
            assert!(matches!(refused, Err(Error::Invalid(_))), "{path}: {refused:?}");
            assert!(!dir.join("out").exists() && !dir.join("evil").exists(), "{path}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn links_and_empty_archives_are_refused() {
        let dir = temp_dir("links");
        for kind in [EntryType::Symlink, EntryType::Link, EntryType::Fifo] {
            let (file, archive) = foreign(&dir, &[("saves", EntryType::Directory), ("saves/a", kind)]);
            assert!(matches!(unpack(&file, "saves", &archive, &dir.join("out")), Err(Error::Invalid(_))), "{kind:?}");
        }
        let (file, archive) = foreign(&dir, &[]);
        assert!(matches!(unpack(&file, "saves", &archive, &dir.join("out")), Err(Error::Invalid(_))));
        assert!(!dir.join("out").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_damaged_archive_leaves_nothing() {
        let dir = temp_dir("damaged");
        write(dir.join("saves/level.dat"), &[7; 5000]);
        let file = dir.join("a.tar.gz");
        let archive = pack(&dir, "saves", &file).unwrap();
        let whole = fs::read(&file).unwrap();
        fs::write(&file, &whole[..whole.len() - 6]).unwrap();
        assert!(matches!(unpack(&file, "saves", &archive, &dir.join("out")), Err(Error::ChecksumMismatch { .. })));
        // Cut off before it was hashed, so only its own checksum can tell.
        let cut = Archive { size: whole.len() as u64 - 6, sha1: crate::http_utils::sha1_hex(&whole[..whole.len() - 6]) };
        assert!(unpack(&file, "saves", &cut, &dir.join("out")).is_err());
        assert!(!dir.join("out").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn nothing_existing_is_overwritten_or_removed() {
        let dir = temp_dir("existing");
        write(dir.join("saves/level.dat"), b"new");
        let archive = pack(&dir, "saves", &dir.join("a.tar.gz")).unwrap();
        assert!(pack(&dir, "saves", &dir.join("a.tar.gz")).is_err());
        write(dir.join("out/saves/level.dat"), b"old");
        assert!(unpack(&dir.join("a.tar.gz"), "saves", &archive, &dir.join("out")).is_err());
        assert_eq!(fs::read(dir.join("out/saves/level.dat")).unwrap(), b"old");
        // A failed pack takes its own unfinished file away.
        assert!(pack(&dir, "missing", &dir.join("b.tar.gz")).is_err());
        assert!(!dir.join("b.tar.gz").exists());
        assert!(pack(&dir, "../saves", &dir.join("b.tar.gz")).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    /// Changes the file it is an archive of while that is being read.
    struct Meddling(PathBuf, u64);

    impl Write for Meddling {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            File::options().write(true).open(&self.0)?.set_len(self.1)?;
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_file_that_changes_meanwhile_is_an_error() {
        let dir = temp_dir("changing");
        for new_size in [10, 100_000] {
            write(dir.join("level.dat"), &[7; 50_000]);
            let mut builder = Builder::new(Meddling(dir.join("level.dat"), new_size));
            let packed = append(&mut builder, &dir.join("level.dat"), "level.dat");
            assert!(matches!(packed, Err(Error::Busy(_))), "{new_size}: {packed:?}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    /// A junction needs no special rights on Windows, unlike a symbolic link.
    #[cfg(windows)]
    #[test]
    fn a_linked_folder_is_not_packed() {
        let dir = temp_dir("junction");
        write(dir.join("elsewhere/level.dat"), b"x");
        fs::create_dir(dir.join("saves")).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([dir.join("saves").join("World"), dir.join("elsewhere")])
            .output()
            .unwrap();
        assert!(made.status.success());
        let refused = pack(&dir, "saves", &dir.join("a.tar.gz"));
        assert!(matches!(refused, Err(Error::Unsupported(_))), "{refused:?}");
        fs::remove_dir(dir.join("saves/World")).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }
}
