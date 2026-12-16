use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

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
pub fn write_json<T: Serialize>(path: impl AsRef<Path>, value: &T) -> Result<(), Error> {
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}-{}.tmp", std::process::id(), NEXT_TMP.fetch_add(1, Ordering::Relaxed)));
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(serde_json::to_string_pretty(value)?.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{read_json, write_json};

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
