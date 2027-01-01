use std::path::Path;

use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncSeek};
use yaminabe_launcher_shared::error::Error;
use super::drive::{APP_FOLDER, Drive};
use super::folder::LocalFolder;
use super::webdav::WebDav;
use crate::commands::launch::now_ms;

/// The folder that the launcher makes for itself where the user lets it.
pub const OWN_FOLDER: &str = "Yaminabe Launcher";

/// How the stored name of an unfinished upload begins, and that of a folder being deleted.
const PART: &str = "part-";
pub(super) const DELETING: &str = "deleting-";

/// Where the cloud folder is kept. Files and folders have IDs, and two of them can have
/// the same name.
pub enum Storage {
    Drive(Drive),
    /// Also a network share, as Windows makes both look alike.
    Folder(LocalFolder),
    WebDav(WebDav),
}

/// A file or folder. Only Google says a file's SHA-1.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudFile {
    pub id: String,
    pub name: String,
    #[serde(rename = "sha1Checksum")]
    pub sha1: Option<String>,
}

/// Where an upload goes.
#[derive(Clone, Copy)]
pub enum Target<'a> {
    New { folder: &'a str, name: &'a str },
    /// The file with this ID gets new content.
    Replace(&'a str),
}

/// Call the same method of whichever storage it is.
macro_rules! each {
    ($storage:expr, $it:ident => $call:expr) => {
        match $storage {
            Storage::Drive($it) => $call,
            Storage::Folder($it) => $call,
            Storage::WebDav($it) => $call,
        }
    };
}

impl Storage {
    /// The ID of the launcher's own folder.
    pub fn top(&self) -> &'static str {
        if let Storage::Drive(_) = self { APP_FOLDER } else { "" }
    }

    /// Check that the storage can be reached, and make the launcher's folder there.
    pub async fn prepare(&self) -> Result<(), Error> {
        match self {
            // Google makes it, and the first request tells whether it can be reached.
            Storage::Drive(_) => Ok(()),
            Storage::Folder(folder) => folder.prepare().await,
            Storage::WebDav(server) => server.prepare().await,
        }
    }

    /// Whether [`Self::list`] has the order in which one server received the files. Else
    /// it follows the clocks of the computers.
    pub fn knows_order(&self) -> bool {
        matches!(self, Storage::Drive(_))
    }

    /// The files and folders in a folder, oldest first.
    pub async fn list(&self, folder: &str) -> Result<Vec<CloudFile>, Error> {
        each!(self, it => it.list(folder).await)
    }

    /// The ID of a folder in `parent`, made if there is none. Two computers that make it
    /// at once then both take the oldest.
    pub async fn ensure_folder(&self, parent: &str, name: &str) -> Result<String, Error> {
        if let Storage::Drive(drive) = self {
            return drive.ensure_folder(parent, name).await;
        }
        let oldest = |files: Vec<CloudFile>| files.into_iter().find(|f| f.name == name).map(|f| f.id);
        if let Some(id) = oldest(self.list(parent).await?) {
            return Ok(id);
        }
        let made = self.create_folder(parent, name).await?;
        Ok(oldest(self.list(parent).await?).unwrap_or(made))
    }

    /// The ID of a new folder in `parent`, also if another one has that name.
    pub async fn create_folder(&self, parent: &str, name: &str) -> Result<String, Error> {
        each!(self, it => it.create_folder(parent, name).await)
    }

    /// Delete a file or a folder for good. One already gone is fine.
    pub async fn delete(&self, id: &str) -> Result<(), Error> {
        each!(self, it => it.delete(id).await)
    }

    /// Delete what broken uploads and deletions have left in a folder, which [`Self::list`]
    /// does not show, or only that of folders called `name`. Goes on after one that cannot
    /// be deleted. No other computer may be uploading an archive to it.
    pub async fn remove_left_overs(&self, folder: &str, name: Option<&str>) -> Result<(), Error> {
        match self {
            // Google only shows an upload once it is whole.
            Storage::Drive(_) => Ok(()),
            Storage::Folder(it) => it.remove_left_overs(folder, name).await,
            Storage::WebDav(it) => it.remove_left_overs(folder, name).await,
        }
    }

    /// The content of a small file, such as the registry.
    pub async fn read(&self, id: &str) -> Result<Vec<u8>, Error> {
        each!(self, it => it.read(id).await)
    }

    /// Download a file of `size` bytes to the new file `to`. `progress` gets the bytes so
    /// far. Whether the content is right is for the caller to check.
    pub async fn download(&self, id: &str, size: u64, to: &Path, progress: impl Fn(u64)) -> Result<(), Error> {
        each!(self, it => it.download(id, size, to, progress).await)
    }

    /// Upload the `size` bytes of `source`, which have the SHA-1 `sha1`, and return the ID
    /// of the file. It only shows once it is whole. `progress` gets the bytes so far.
    pub async fn upload(
        &self,
        target: Target<'_>,
        source: &mut (impl AsyncRead + AsyncSeek + Unpin),
        size: u64,
        sha1: &str,
        progress: impl Fn(u64),
    ) -> Result<String, Error> {
        each!(self, it => it.upload(target, source, size, sha1, progress).await)
    }
}

// Outside Google, an ID is the path from the launcher's folder, with `/` at the end of a
// folder's. Each name on the way begins with a stamp that makes it the only one, as in
// `1798091788713-0f3a9c21~saves-7.tar.gz`.

/// What a file called `name` in the storage is called here, or `None` for one that the
/// launcher did not finish or does not know.
pub(super) fn name_in(stored: &str) -> Option<&str> {
    let (stamp, name) = stored.split_once('~')?;
    let (time, random) = stamp.split_once('-')?;
    let is_stamp = time.len() == 13
        && time.bytes().all(|b| b.is_ascii_digit())
        && random.len() == 8
        && random.bytes().all(|b| b.is_ascii_hexdigit());
    // A name with these would lead to another place on Windows.
    (is_stamp && !name.is_empty() && !name.contains(['/', '\\', ':'])).then_some(name)
}

/// Whether a stored file or folder is a left-over, for [`Storage::remove_left_overs`].
pub(super) fn is_left_over(stored: &str, name: Option<&str>) -> bool {
    if let Some(deleted) = stored.strip_prefix(DELETING) {
        return name.is_none_or(|name| name_in(deleted) == Some(name));
    }
    if name.is_some() {
        return false;
    }
    let Some(part) = stored.strip_prefix(PART) else { return false };
    // Small files are also written while another computer uploads, but that takes no day.
    let is_old = |time: i64| now_ms() - time > 24 * 60 * 60 * 1000;
    part.ends_with(".tar.gz") || name_in(part).is_some() && part[..13].parse().is_ok_and(is_old)
}

/// The stored name of a new file or folder `name`.
pub(super) fn stamped(name: &str) -> Result<String, Error> {
    stamped_at(now_ms(), name)
}

/// As [`stamped`], after those of that name among `others`, whatever the clock says.
pub(super) fn stamped_after(name: &str, others: &[CloudFile]) -> Result<String, Error> {
    let time = |file: &CloudFile| last_part(&file.id).get(..13)?.parse::<i64>().ok();
    let last = others.iter().filter(|f| f.name == name).filter_map(time).max();
    stamped_at(now_ms().max(last.map_or(0, |last| last + 1)), name)
}

fn stamped_at(time: i64, name: &str) -> Result<String, Error> {
    let mut random = [0; 4];
    getrandom::fill(&mut random).map_err(std::io::Error::other)?;
    Ok(format!("{time:013}-{:08x}~{name}", u32::from_le_bytes(random)))
}

/// Refuse an ID that leads out of the launcher's folder. Other computers write them.
pub(super) fn check_id(id: &str) -> Result<(), Error> {
    let path = id.strip_suffix('/').unwrap_or(id);
    if id.is_empty() || path.split('/').all(|part| name_in(part).is_some()) {
        return Ok(());
    }
    Err(Error::Invalid(format!("'{id}' is not a file of the cloud folder")))
}

/// The ID of the folder that a file or folder is in.
pub(super) fn parent_of(id: &str) -> &str {
    &id[..id.len() - last_part(id).len()]
}

/// An ID without that of its folder.
fn last_part(id: &str) -> &str {
    let path = id.strip_suffix('/').unwrap_or(id);
    &id[path.rfind('/').map_or(0, |at| at + 1)..]
}

/// Where an upload is collected, and the ID it gets once it is whole.
pub(super) fn places(target: Target<'_>) -> Result<(String, String), Error> {
    Ok(match target {
        Target::New { folder, name } => {
            check_id(folder)?;
            let stored = stamped(name)?;
            (format!("{folder}{PART}{stored}"), format!("{folder}{stored}"))
        }
        Target::Replace(id) => {
            check_id(id)?;
            (format!("{}{PART}{}", parent_of(id), stamped("replace")?), id.to_string())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paths_of_the_cloud_folder_are_ids() {
        let (folder, file) = (stamped("1").unwrap(), stamped("saves-7.tar.gz").unwrap());
        assert_eq!(name_in(&file), Some("saves-7.tar.gz"));
        let id = format!("{folder}/{file}");
        check_id(&id).unwrap();
        check_id(&format!("{folder}/")).unwrap();
        assert_eq!(parent_of(&id), format!("{folder}/"));
        assert_eq!(parent_of(&format!("{folder}/")), "");
        for bad in ["..", "/", "C:/a", "saves", &format!("{folder}/../{file}"), &format!("{file}\\..\\..\\a"), &format!("{folder}//{file}")] {
            assert!(check_id(bad).is_err(), "{bad}");
        }
        assert_eq!(name_in(&format!("{PART}{file}")), None);
    }

    #[test]
    fn a_new_folder_comes_after_the_others_of_its_name() {
        let ahead = CloudFile { id: format!("9000000000000-{:08x}~1/", 5), name: "1".into(), sha1: None };
        assert!(stamped_after("1", &[ahead]).unwrap().starts_with("9000000000001-"));
    }
    #[test]
    fn only_what_nobody_writes_any_more_is_a_left_over() {
        let old = "1798091788713-0f3a9c21~";
        for left in ["part-PC-saves-7.tar.gz".into(), format!("part-{}", stamped("saves-7.tar.gz").unwrap()), format!("part-{old}replace"), format!("deleting-{old}folder")] {
            assert!(is_left_over(&left, None), "{left}");
            assert_eq!(is_left_over(&left, Some("folder")), left.starts_with(DELETING), "{left}");
            assert!(!is_left_over(&left, Some("1")), "{left}");
        }
        for kept in [format!("part-{}", stamped("replace").unwrap()), format!("{old}saves-7.tar.gz"), "part-of my notes.txt".into(), "my.tar.gz".into()] {
            assert!(!is_left_over(&kept, None), "{kept}");
        }
    }
}
