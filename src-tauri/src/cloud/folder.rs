use std::io::{ErrorKind, SeekFrom};
use std::path::{Path, PathBuf};

use log::warn;
use sha1::{Digest, Sha1};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt, AsyncWriteExt};
use yaminabe_launcher_shared::error::Error;
use super::storage::{
    CloudFile, DELETING, OWN_FOLDER, Target, check_id, is_left_over, name_in, parent_of, places, stamped, stamped_after,
};
use super::sync::blocking;
use crate::json::{remove_file, replace_file, retry_while_open};

/// How much of a file is copied at once.
const PART: usize = 1024 * 1024;

/// The launcher's folder in one that the user picked, on a drive or a network share.
// shortcut: Windows can show an old list of a share's folder for some seconds, so that
// two computers may upload at once; the next sync then asks which version to keep.
pub struct LocalFolder {
    picked: PathBuf,
    own: PathBuf,
}

impl LocalFolder {
    pub fn new(picked: &Path) -> Self {
        // Picking the launcher's own folder on another computer means the same.
        let own = if picked.ends_with(OWN_FOLDER) { picked.to_path_buf() } else { picked.join(OWN_FOLDER) };
        LocalFolder { picked: picked.to_path_buf(), own }
    }

    /// Whether the launcher's folder is `root` or in it.
    pub fn is_in(&self, root: &str) -> bool {
        Path::new(&self.own.to_string_lossy().to_lowercase()).starts_with(root.to_lowercase())
    }

    pub async fn prepare(&self) -> Result<(), Error> {
        let (picked, own) = (self.picked.clone(), self.own.clone());
        blocking(move || {
            // Not made anew, as the drive may only be missing.
            if !picked.is_absolute() || !picked.is_dir() {
                return Err(Error::Cloud(format!(
                    "the folder '{}' cannot be reached. Check that its drive or network share is connected.",
                    picked.display()
                )));
            }
            if !own.is_dir() {
                std::fs::create_dir(&own)?;
            }
            Ok(())
        })
        .await
    }

    fn path(&self, id: &str) -> Result<PathBuf, Error> {
        check_id(id)?;
        Ok(self.own.join(id))
    }

    pub async fn list(&self, folder: &str) -> Result<Vec<CloudFile>, Error> {
        let (path, folder) = (self.path(folder)?, folder.to_string());
        blocking(move || {
            let mut files = Vec::new();
            for entry in std::fs::read_dir(path)? {
                let entry = entry?;
                let stored = entry.file_name();
                let Some((stored, name)) = stored.to_str().and_then(|stored| Some((stored, name_in(stored)?))) else {
                    continue;
                };
                let end = if entry.file_type()?.is_dir() { "/" } else { "" };
                files.push(CloudFile { id: format!("{folder}{stored}{end}"), name: name.to_string(), sha1: None });
            }
            files.sort_unstable_by(|a, b| a.id.cmp(&b.id));
            Ok(files)
        })
        .await
    }

    pub async fn create_folder(&self, parent: &str, name: &str) -> Result<String, Error> {
        let id = format!("{parent}{}/", stamped_after(name, &self.list(parent).await?)?);
        tokio::fs::create_dir(self.path(&id)?).await?;
        Ok(id)
    }

    pub async fn delete(&self, id: &str) -> Result<(), Error> {
        let path = self.path(id)?;
        if !id.ends_with('/') {
            return blocking(move || Ok(remove_file(&path)?)).await;
        }
        let name = path.file_name().and_then(|stored| name_in(stored.to_str()?)).unwrap_or("folder");
        let old = self.own.join(format!("{}{DELETING}{}", parent_of(id), stamped(name)?));
        blocking(move || {
            // In one step, so that nobody finds half of it.
            match replace_file(&path, &old) {
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
                renamed => renamed?,
            }
            // Tried again by `remove_left_overs`.
            if let Err(e) = retry_while_open(|| std::fs::remove_dir_all(&old)) {
                warn!("cannot remove {}, which is not used any more: {e}", old.display());
            }
            Ok(())
        })
        .await
    }

    pub async fn remove_left_overs(&self, folder: &str, name: Option<&str>) -> Result<(), Error> {
        let (path, name) = (self.path(folder)?, name.map(str::to_string));
        blocking(move || {
            let mut all = Ok(());
            for entry in std::fs::read_dir(path)? {
                let entry = entry?;
                if !entry.file_name().to_str().is_some_and(|stored| is_left_over(stored, name.as_deref())) {
                    continue;
                }
                let (path, is_dir) = (entry.path(), entry.file_type()?.is_dir());
                let removed = if is_dir { retry_while_open(|| std::fs::remove_dir_all(&path)) } else { remove_file(&path) };
                if let Err(e) = removed && e.kind() != ErrorKind::NotFound {
                    all = all.and(Err(Error::Cloud(format!("'{}' cannot be removed: {e}", path.display()))));
                }
            }
            all
        })
        .await
    }

    pub async fn read(&self, id: &str) -> Result<Vec<u8>, Error> {
        let path = self.path(id)?;
        blocking(move || Ok(retry_while_open(|| std::fs::read(&path))?)).await
    }

    pub async fn download(&self, id: &str, size: u64, to: &Path, progress: impl Fn(u64)) -> Result<(), Error> {
        let mut from = tokio::fs::File::open(self.path(id)?).await?;
        if from.metadata().await?.len() != size {
            return Err(Error::Cloud("the file does not have the size that it should have.".into()));
        }
        let mut file = tokio::fs::File::create_new(to).await?;
        let copied = copy(&mut from, &mut file, progress).await;
        drop(file);
        if copied.is_err() {
            tokio::fs::remove_file(to).await.ok();
        }
        copied.map(|_| ())
    }

    pub async fn upload(
        &self,
        target: Target<'_>,
        source: &mut (impl AsyncRead + AsyncSeek + Unpin),
        _size: u64,
        sha1: &str,
        progress: impl Fn(u64),
    ) -> Result<String, Error> {
        let (part, id) = places(target)?;
        let (part, to) = (self.own.join(part), self.path(&id)?);
        if let Target::Replace(_) = target
            && !tokio::fs::try_exists(&to).await?
        {
            return Err(Error::Cloud("the file is not there any more.".into()));
        }
        let copied = async {
            source.seek(SeekFrom::Start(0)).await?;
            let mut file = tokio::fs::File::create(&part).await?;
            let hex = copy(source, &mut file, progress).await?;
            drop(file);
            if !hex.eq_ignore_ascii_case(sha1) {
                return Err(Error::ChecksumMismatch { resource: id.clone(), sha1: sha1.to_string(), hex });
            }
            let (part, to) = (part.clone(), to);
            blocking(move || Ok(replace_file(&part, &to)?)).await
        }
        .await;
        if let Err(e) = copied {
            tokio::fs::remove_file(&part).await.ok();
            return Err(e);
        }
        Ok(id)
    }
}

/// Copy all of `from` and return its SHA-1, once it is safely on the drive.
async fn copy(
    from: &mut (impl AsyncRead + Unpin),
    to: &mut tokio::fs::File,
    progress: impl Fn(u64),
) -> Result<String, Error> {
    let (mut part, mut sha1, mut done) = (vec![0; PART], Sha1::new(), 0);
    loop {
        let read = from.read(&mut part).await?;
        if read == 0 {
            // `sync_all` alone drops the error of the last write, such as of a full drive.
            to.flush().await?;
            to.sync_all().await?;
            return Ok(sha1.finalize().iter().map(|b| format!("{b:02x}")).collect());
        }
        sha1.update(&part[..read]);
        to.write_all(&part[..read]).await?;
        done += read as u64;
        progress(done);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::copy;

    #[tokio::test]
    async fn a_failed_last_write_is_an_error() {
        let path = std::env::temp_dir().join(format!("yaminabe-last-write-{}", std::process::id()));
        // Windows refuses a write to what another handle has locked, as it does on a full drive.
        let locked = std::fs::File::create(&path).unwrap();
        locked.lock().unwrap();
        let mut file = tokio::fs::OpenOptions::new().write(true).open(&path).await.unwrap();
        let copied = copy(&mut &b"a small file"[..], &mut file, |_| {}).await;
        drop(locked);
        std::fs::remove_file(&path).unwrap();
        assert!(copied.is_err());
    }
}
