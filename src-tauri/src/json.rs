use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Serialize;
use yaminabe_launcher_shared::error::Error;

pub fn read_json<T: DeserializeOwned>(path: impl AsRef<Path>) -> Result<T, Error> {
    // As bytes, so that a file that is not text counts as damaged JSON.
    let content = std::fs::read(path)?;
    Ok(serde_json::from_slice(&content)?)
}

pub fn read_json_or_default<T>(path: impl AsRef<Path>) -> Result<T, Error>
where
    T: DeserializeOwned + Default,
{
    let path = path.as_ref();
    if !path.exists() {
        return Ok(T::default());
    }
    read_json(path)
}

/// Save `value` as JSON through [`write_file`].
pub fn write_json<T: Serialize>(path: impl AsRef<Path>, value: &T) -> Result<(), Error> {
    write_file(path, serde_json::to_string_pretty(value)?.as_bytes())
}

/// Write `bytes` to a temp file next to `path`, then rename it over `path`, so
/// a crash mid-write leaves the old file whole, or none, instead of an empty or
/// cut-off one. Every write has its own temp file, so two writes can't mix.
/// It may wait up to a second, so a Tauri command that calls it is `async`, off
/// the main thread, unless it must run one call at a time.
pub fn write_file(path: impl AsRef<Path>, bytes: &[u8]) -> Result<(), Error> {
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}-{}.tmp", std::process::id(), NEXT_TMP.fetch_add(1, Ordering::Relaxed)));
    let written = std::fs::File::create(&tmp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| replace_file(tmp.as_ref(), path));
    if written.is_err() {
        std::fs::remove_file(&tmp).ok();
    }
    Ok(written?)
}

/// Rename `from` to `to`, also while another program has one of them open. A file
/// at `to` is replaced.
pub fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    retry_while_open(|| std::fs::rename(from, to))
}

/// Remove the file at `path`, if there is one, also while another program has
/// it open.
pub fn remove_file(path: &Path) -> std::io::Result<()> {
    match retry_while_open(|| std::fs::remove_file(path)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Run `access` on a file. Windows refuses it while another program, such as a
/// virus scanner, has the file open, so it is tried again for up to a second.
pub fn retry_while_open<T>(access: impl Fn() -> std::io::Result<T>) -> std::io::Result<T> {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    for _ in 0..20 {
        match access() {
            Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(ACCESS_DENIED | SHARING_VIOLATION)) => {
                std::thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
    access()
}

#[cfg(test)]
mod tests {
    use super::{read_json, remove_file, write_json};
    use yaminabe_launcher_shared::error::Error;

    #[test]
    fn a_file_that_is_not_text_is_damaged_json() {
        let path = std::env::temp_dir().join(format!("yaminabe-not-text-{}", std::process::id()));
        std::fs::write(&path, b"[\"\xff\xfe\"]").unwrap();
        assert!(matches!(read_json::<Vec<String>>(&path), Err(Error::ParseJson(_))));
        std::fs::remove_file(&path).unwrap();
    }

    /// A sync app reading the file only delays its removal.
    #[cfg(windows)]
    #[test]
    fn a_file_another_program_has_open_is_removed_once_closed() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = std::env::temp_dir().join(format!("yaminabe-remove-test-{}", std::process::id()));
        std::fs::write(&path, "").unwrap();
        let open = std::fs::File::options().read(true).share_mode(1).open(&path).unwrap();
        assert!(std::fs::remove_file(&path).is_err());
        let reader = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            drop(open);
        });
        remove_file(&path).unwrap();
        assert!(!path.exists());
        remove_file(&path).unwrap();
        reader.join().unwrap();
    }

    #[test]
    fn writing_replaces_the_file_and_leaves_no_temp_file() {
        let dir = std::env::temp_dir().join(format!("yaminabe-json-test-{}", std::process::id()));
        let path = dir.join("settings.json");
        write_json(&path, &vec![1]).unwrap();
        write_json(&path, &vec![2, 3]).unwrap();
        assert_eq!(read_json::<Vec<u32>>(&path).unwrap(), [2, 3]);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Another program may have the file open for a moment. A save waits for it,
    /// and one that has to give up leaves no temp file behind.
    #[cfg(windows)]
    #[test]
    fn a_save_waits_for_a_program_that_has_the_file_open() {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ: u32 = 1;
        let dir = std::env::temp_dir().join(format!("yaminabe-json-open-{}", std::process::id()));
        let path = dir.join("settings.json");
        write_json(&path, &vec![1]).unwrap();
        let open = || std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(&path).unwrap();

        let held = open();
        assert!(write_json(&path, &vec![2]).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            drop(held);
        });
        write_json(&path, &vec![3]).unwrap();
        release.join().unwrap();
        assert_eq!(read_json::<Vec<u32>>(&path).unwrap(), [3]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn saves_of_one_file_at_the_same_time_leave_it_whole() {
        let dir = std::env::temp_dir().join(format!("yaminabe-json-race-{}", std::process::id()));
        let path = dir.join("settings.json");
        std::thread::scope(|scope| {
            for len in 1..=8 {
                let path = &path;
                scope.spawn(move || {
                    for _ in 0..50 {
                        write_json(path, &vec![len; len * 100]).unwrap();
                    }
                });
            }
        });
        let saved = read_json::<Vec<usize>>(&path).unwrap();
        assert!(saved.iter().all(|&n| n * 100 == saved.len()));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
