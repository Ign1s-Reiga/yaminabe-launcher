use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Serialize;
use yaminabe_launcher_shared::error::Error;

pub fn read_json<T: DeserializeOwned>(path: impl AsRef<Path>) -> Result<T, Error> {
    let content = std::fs::read_to_string(path)?;
    Ok(serde_json::from_str(&content)?)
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

/// Write `value` to a temp file next to `path`, then rename it over `path`, so
/// a crash mid-write leaves the old file whole instead of an empty or cut-off
/// one. Every write has its own temp file, so two saves of one file can't mix.
/// It may wait up to a second, so a Tauri command that calls it is `async`, off
/// the main thread, unless it must run one call at a time.
pub fn write_json<T: Serialize>(path: impl AsRef<Path>, value: &T) -> Result<(), Error> {
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}-{}.tmp", std::process::id(), NEXT_TMP.fetch_add(1, Ordering::Relaxed)));
    let text = serde_json::to_string_pretty(value)?;
    let written = std::fs::File::create(&tmp)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| replace_file(tmp.as_ref(), path));
    if written.is_err() {
        std::fs::remove_file(&tmp).ok();
    }
    Ok(written?)
}

/// Rename `from` over `to`. Windows refuses that while another program, such as
/// a virus scanner, has `to` open, or for a folder any file in `from`, so it is
/// tried again for up to a second.
pub fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    for _ in 0..20 {
        match std::fs::rename(from, to) {
            Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(ACCESS_DENIED | SHARING_VIOLATION)) => {
                std::thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
    std::fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::{read_json, replace_file, write_json};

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

    /// Windows won't rename a folder while any file in it is open, even with full
    /// sharing, as a virus scanner may do with a file just written.
    #[cfg(windows)]
    #[test]
    fn a_folder_rename_waits_for_a_program_that_has_a_file_in_it_open() {
        let dir = std::env::temp_dir().join(format!("yaminabe-json-folder-{}", std::process::id()));
        let staging = dir.join("1.20.1-forge.tmp");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("1.20.1-forge.json"), "{}").unwrap();
        let held = std::fs::File::open(staging.join("1.20.1-forge.json")).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            drop(held);
        });
        replace_file(&staging, &dir.join("1.20.1-forge")).unwrap();
        release.join().unwrap();
        assert!(dir.join("1.20.1-forge").join("1.20.1-forge.json").is_file());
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
