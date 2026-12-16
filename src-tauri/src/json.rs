use std::io::Write;
use std::path::Path;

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

/// Write `value` to `<path>.tmp`, then rename it over `path`, so a crash
/// mid-write leaves the old file whole instead of an empty or cut-off one.
pub fn write_json<T: Serialize>(path: impl AsRef<Path>, value: &T) -> Result<(), Error> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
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
        assert!(!dir.join("settings.json.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
