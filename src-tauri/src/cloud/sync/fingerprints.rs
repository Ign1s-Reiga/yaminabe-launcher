use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use yaminabe_launcher_shared::datamodels::{InstanceMeta, SandboxSettings};
use yaminabe_launcher_shared::error::Error;
use crate::archive::is_instance_record;
use crate::commands::instance::{LAUNCHER_DIR, instance_meta_file};
use crate::http_utils::sha1_hex;
use crate::json::read_json;

/// How 2.0.0-beta.1 recorded a sandbox that was never set, and 2.1.0 one that was only
/// switched off.
const UNSET_IN_BETA_1: &str = r#","sandbox":{"enabled":false,"network":"standard","domains":[]}"#;

/// The launcher's records of the files that the mods and the modpack brought.
pub(super) const MOD_RECORDS: [&str; 3] = ["modlist.json", "pack_files.json", "untracked_files.json"];

/// The state of each synced path that exists, by which a change is noticed.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct Fingerprints(BTreeMap<String, String>);

impl Fingerprints {
    /// `with_mods` says whether the mods are synced.
    pub fn of(dir: &Path, paths: &BTreeSet<String>, with_mods: bool) -> Result<Self, Error> {
        let mut found = Self::default();
        for path in paths {
            let fingerprint = if path == LAUNCHER_DIR {
                Some(of_records(dir, with_mods)?)
            } else {
                of_path(&dir.join(path), path)?
            };
            found.set(path, fingerprint);
        }
        Ok(found)
    }

    pub fn set(&mut self, path: &str, fingerprint: Option<String>) {
        self.0.extend(fingerprint.map(|fingerprint| (path.to_string(), fingerprint)));
    }

    pub fn get(&self, path: &str) -> Option<&String> {
        self.0.get(path)
    }

    pub fn has(&self, path: &str) -> bool {
        self.0.contains_key(path)
    }
}

/// A hash that changes with the file or folder at `path`, or `None` without one.
/// Reading whole worlds would take too long, so it goes by sizes and times.
pub(super) fn of_path(path: &Path, name: &str) -> Result<Option<String>, Error> {
    let mut listing = String::new();
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        meta => list(path, name, &meta?, &mut listing)?,
    }
    Ok(Some(sha1_hex(listing.as_bytes())))
}

/// The same for the launcher's records. They are few, and often saved without a
/// change, so their content counts, without what belongs to this computer and
/// when it was last played, which also a launch that failed changes. The records
/// of the mods only count while those are synced.
pub(super) fn of_records(dir: &Path, with_mods: bool) -> Result<String, Error> {
    hash_records(dir, with_mods, false)
}

/// The same as 2.0 to 2.1.1 had it, which also wrote that a sandbox is off.
pub(super) fn of_records_with_sandbox_off(dir: &Path, with_mods: bool) -> Result<String, Error> {
    hash_records(dir, with_mods, true)
}

fn hash_records(dir: &Path, with_mods: bool, with_sandbox_off: bool) -> Result<String, Error> {
    let mut listing = String::new();
    for record in records(dir)?.into_iter().filter(|r| with_mods || !MOD_RECORDS.contains(&r.as_str())) {
        let bytes = if record == "instance.json" {
            let meta: InstanceMeta = read_json(instance_meta_file(dir))?;
            let add_off = with_sandbox_off && !meta.sandbox.enabled;
            let is_unset = meta.sandbox == SandboxSettings::default();
            let mut json = serde_json::to_string(&InstanceMeta {
                jre_path: String::new(),
                ram_mb: 0,
                last_played: None,
                played: Default::default(),
                ..meta
            })?;
            if add_off && is_unset {
                json.insert_str(json.len() - 1, UNSET_IN_BETA_1);
            } else if add_off {
                json = json.replacen(r#""sandbox":{"#, r#""sandbox":{"enabled":false,"#, 1);
            }
            json.into_bytes()
        } else {
            fs::read(dir.join(LAUNCHER_DIR).join(&record))?
        };
        listing.push_str(&format!("{record}\n{}\n", sha1_hex(&bytes)));
    }
    Ok(sha1_hex(listing.as_bytes()))
}

/// The names of the launcher's files that describe the instance.
pub(super) fn records(dir: &Path) -> Result<BTreeSet<String>, Error> {
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(dir.join(LAUNCHER_DIR))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_instance_record(&name) && entry.file_type()?.is_file() {
            names.insert(name);
        }
    }
    Ok(names)
}

fn list(path: &Path, name: &str, meta: &fs::Metadata, listing: &mut String) -> Result<(), Error> {
    if !meta.is_dir() {
        let time = meta.modified()?.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        listing.push_str(&format!("{name}\n{} {time}\n", meta.len()));
        return Ok(());
    }
    listing.push_str(&format!("{name}/\n"));
    let mut entries = fs::read_dir(path)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = format!("{name}/{}", entry.file_name().to_string_lossy());
        list(&entry.path(), &name, &entry.metadata()?, listing)?;
    }
    Ok(())
}
