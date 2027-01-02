use std::collections::{BTreeMap, HashSet};
use std::io::Cursor;
use std::time::Duration;

use log::warn;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use yaminabe_launcher_shared::datamodels::{CloudInstance, RunningMarker};
use yaminabe_launcher_shared::error::Error;
use super::storage::{CloudFile, Storage, Target};
use crate::commands::launch::now_ms;
use crate::http_utils::sha1_hex;

const INSTANCES_FOLDER: &str = "instances";
const REGISTRY_FILE: &str = "registry.json";

/// Left in the folder of an instance that was deleted, for the computers that still
/// sync it. A manifest uploaded later counts more.
const DELETED_FILE: &str = "deleted.json";

/// A file whose layout has a version. A launcher leaves a newer one alone.
trait Versioned {
    const FORMAT: u32;
}

impl Versioned for Registry {
    const FORMAT: u32 = 1;
}

/// Since 2 a modpack's mods can be left out, for each computer to get from the
/// pack's site, and `*` stands for no folders. 1.7.1 would launch without the mods.
impl Versioned for Manifest {
    const FORMAT: u32 = 2;
}

/// How often an entry is written again after another computer overwrote it.
const MAX_SAVES: u32 = 4;

/// How often an upload renews its lock, and how long one counts that is not
/// renewed any more, as after a crash. The computers' clocks may differ a little.
const LOCK_RENEWAL: Duration = Duration::from_secs(2 * 60);
const LOCK_LIFETIME_MS: i64 = 15 * 60 * 1000;

/// The list of the instances in the cloud. It is only an index: what counts are
/// the manifests, from which [`CloudFolder::repair`] can make it again.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Registry {
    format: u32,
    pub instances: Vec<CloudInstance>,
    /// Uploads that are under way or broke off, for the other computers to see
    /// before they launch. Only a notice: the lock is what keeps two apart.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    uploads: Vec<Upload>,
}

/// Says that a computer has changes of an instance that are not uploaded yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Upload {
    instance: String,
    #[serde(flatten)]
    by: RunningMarker,
}

impl Upload {
    fn is_by(&self, instance: &str, computer: &str) -> bool {
        self.instance == instance && self.by.computer == computer
    }
}

/// One revision of an instance. It is uploaded after its archives and never
/// changed, so a revision with a manifest is complete.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    format: u32,
    pub instance: CloudInstance,
    pub archives: Vec<ArchiveRef>,
}

/// An archive of a revision. The ID names it, as two computers that upload at
/// once make two files of the same name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveRef {
    /// The file or folder of the instance it holds.
    pub path: String,
    pub file_id: String,
    pub size: u64,
    pub sha1: String,
}

#[derive(Deserialize)]
struct FormatOnly {
    format: u32,
}

impl Registry {
    fn new(instances: Vec<CloudInstance>) -> Self {
        Registry { format: Self::FORMAT, instances, uploads: Vec::new() }
    }
}

impl Manifest {
    pub fn new(instance: CloudInstance, archives: Vec<ArchiveRef>) -> Self {
        Manifest { format: Self::FORMAT, instance, archives }
    }

    /// The archive that holds the instance's file or folder `path`.
    pub fn archive_of(&self, path: &str) -> Option<&ArchiveRef> {
        self.archives.iter().find(|a| a.path == path)
    }
}

/// The name an archive of `path` gets in the cloud.
pub fn archive_name(path: &str, revision: u64) -> String {
    format!("{path}-{revision}.tar.gz")
}

/// Each computer has a marker of its own, as in the instance's folder, so that no
/// two write the same file.
fn running_file(computer: &str) -> String {
    format!("running-{computer}.json")
}

/// Says that a computer is uploading the instance. Not a field of the registry, as
/// two computers saving that at once would drop each other's lock.
fn lock_file(computer: &str) -> String {
    format!("uploading-{computer}.json")
}

fn marker_of(computer: &str) -> RunningMarker {
    RunningMarker { computer: computer.to_string(), seen: now_ms(), pid: None, program: None }
}

/// How long an instance was played on one computer. Each has a file of its own, so that no
/// two write the same one.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlayedOn {
    computer: String,
    play_ms: u64,
}

/// The revision in a name such as `saves-7.tar.gz`.
fn revision_in(name: &str, extension: &str) -> Option<u64> {
    name.strip_suffix(extension)?.rsplit_once('-')?.1.parse().ok()
}

fn manifest_revision(file: &CloudFile) -> Option<u64> {
    file.name.starts_with("manifest-").then(|| revision_in(&file.name, ".json"))?
}

fn newest_revision(files: &[CloudFile]) -> Option<u64> {
    files.iter().filter_map(manifest_revision).max()
}

/// The launcher's folder in the storage that the user has chosen.
pub struct CloudFolder<'a> {
    pub(super) storage: &'a Storage,
    instances: String,
}

impl<'a> CloudFolder<'a> {
    pub async fn open(storage: &'a Storage) -> Result<Self, Error> {
        storage.prepare().await?;
        let instances = storage.ensure_folder(storage.top(), INSTANCES_FOLDER).await?;
        Ok(CloudFolder { storage, instances })
    }

    /// Tells this cloud from others, such as another account's.
    pub fn id(&self) -> &str {
        &self.instances
    }

    /// The ID of the folder that holds an instance's archives and manifests.
    pub async fn instance_folder(&self, id: &str) -> Result<String, Error> {
        self.storage.ensure_folder(&self.instances, id).await
    }

    pub async fn registry(&self) -> Result<Registry, Error> {
        match self.registry_file().await? {
            Some(file) => self.read(&file.id).await,
            None => Ok(Registry::new(Vec::new())),
        }
    }

    /// Every launcher uses the oldest, should two have made one at once.
    async fn registry_file(&self) -> Result<Option<CloudFile>, Error> {
        Ok(self.storage.list(self.storage.top()).await?.into_iter().find(|f| f.name == REGISTRY_FILE))
    }

    async fn write_registry(&self, registry: &Registry) -> Result<(), Error> {
        let existing = self.registry_file().await?;
        let target = match &existing {
            Some(file) => Target::Replace(&file.id),
            None => Target::New { folder: self.storage.top(), name: REGISTRY_FILE },
        };
        self.write(target, registry).await?;
        Ok(())
    }

    /// Bring the registry in line with the manifests and return it. This adds an
    /// entry that another computer's save dropped, and removes one whose folder
    /// the user deleted.
    pub async fn repair(&self) -> Result<Registry, Error> {
        let old = match self.registry().await {
            Ok(registry) => registry,
            Err(Error::ParseJson(e)) => {
                warn!("the cloud registry is damaged, making it again: {e}");
                Registry::new(Vec::new())
            }
            Err(e) => return Err(e),
        };
        let mut instances: Vec<CloudInstance> = Vec::new();
        for folder in self.storage.list(&self.instances).await? {
            let files = self.storage.list(&folder.id).await?;
            // Without a manifest, its first upload is unfinished.
            let Some(revision) = newest_revision(&files) else { continue };
            let known = old.instances.iter().find(|i| i.id == folder.name && i.revision == revision);
            let instance = match known {
                Some(instance) => instance.clone(),
                None => match self.manifests(&files, revision).await?.into_iter().next() {
                    Some(manifest) => manifest.instance,
                    None => continue,
                },
            };
            match instances.iter_mut().find(|i| i.id == instance.id) {
                Some(other) if other.revision < instance.revision => *other = instance,
                Some(_) => {}
                None => instances.push(instance),
            }
        }
        let new = Registry { uploads: old.uploads.clone(), ..Registry::new(instances) };
        if new != old {
            self.write_registry(&new).await?;
        }
        Ok(new)
    }

    /// The manifests of an instance's newest revision. More than one means that
    /// computers uploaded at once, and the user has to say which to keep.
    pub async fn newest(&self, id: &str) -> Result<Vec<Manifest>, Error> {
        let files = self.storage.list(&self.instance_folder(id).await?).await?;
        match newest_revision(&files) {
            Some(revision) => self.manifests(&files, revision).await,
            None => Ok(Vec::new()),
        }
    }

    /// Whether a revision was published, also if a later one is there by now.
    pub async fn has(&self, manifest: &Manifest) -> Result<bool, Error> {
        let files = self.storage.list(&self.instance_folder(&manifest.instance.id).await?).await?;
        Ok(self.manifests(&files, manifest.instance.revision).await?.contains(manifest))
    }

    /// Do `work`, which uploads an instance, while other computers can't. Fails if
    /// one of them is uploading it already.
    pub async fn locked<T>(
        &self,
        id: &str,
        computer: &str,
        work: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        let folder = self.instance_folder(id).await?;
        let name = lock_file(computer);
        // Left by a crash.
        for old in self.storage.list(&folder).await?.iter().filter(|f| f.name == name) {
            self.storage.delete(&old.id).await?;
        }
        let lock = self.write(Target::New { folder: &folder, name: &name }, &marker_of(computer)).await?;
        let renew = async {
            loop {
                tokio::time::sleep(LOCK_RENEWAL).await;
                if let Err(e) = self.write(Target::Replace(&lock), &marker_of(computer)).await {
                    warn!("cannot renew the lock of '{id}' in the cloud: {e}");
                }
            }
        };
        let done = match self.locked_before(&folder, &lock).await {
            Ok(None) => tokio::select! {
                done = work => done,
                () = renew => unreachable!("it does not end"),
            },
            Ok(Some(other)) => Err(Error::Busy(format!(
                "{other} is uploading this instance. Try again when it is done, or in 15 minutes if it was switched off"
            ))),
            Err(e) => Err(e),
        };
        if let Err(e) = self.storage.delete(&lock).await {
            warn!("cannot remove the lock of '{id}' in the cloud, which other computers now wait for: {e}");
        }
        done
    }

    /// The computer whose lock on an instance is older than `lock` and still counts.
    /// Of two that lock at once, only the later one so gives way, or both where it
    /// cannot be told which that is.
    async fn locked_before(&self, folder: &str, lock: &str) -> Result<Option<String>, Error> {
        let files = self.storage.list(folder).await?;
        let own = files.iter().position(|f| f.id == lock).unwrap_or(files.len());
        let end = if self.storage.knows_order() { own } else { files.len() };
        let earlier = files[..end].iter().filter(|f| f.id != lock && f.name.starts_with("uploading-"));
        let now = now_ms();
        let holder = self.markers(earlier).await.into_iter().find(|m| (now - m.seen).abs() < LOCK_LIFETIME_MS);
        Ok(holder.map(|marker| marker.computer))
    }

    async fn manifests(&self, files: &[CloudFile], revision: u64) -> Result<Vec<Manifest>, Error> {
        let mut manifests = Vec::new();
        for file in files.iter().filter(|f| manifest_revision(f) == Some(revision)) {
            manifests.push(self.read(&file.id).await?);
        }
        Ok(manifests)
    }

    /// Make a revision count, once all its archives are uploaded. `false` means
    /// that another computer has published this revision or a later one, so the
    /// user has to say which to keep.
    pub async fn publish(&self, manifest: &Manifest) -> Result<bool, Error> {
        let instance = &manifest.instance;
        let folder = self.instance_folder(&instance.id).await?;
        if newest_revision(&self.storage.list(&folder).await?).is_some_and(|newest| newest >= instance.revision) {
            return Ok(false);
        }
        let name = format!("manifest-{}.json", instance.revision);
        self.write(Target::New { folder: &folder, name: &name }, manifest).await?;
        // Another computer may have done the same since the look above.
        let published = self.storage.list(&folder).await?.iter().filter_map(manifest_revision).filter(|r| *r >= instance.revision).count();
        if published > 1 {
            return Ok(false);
        }
        self.save_entry(instance).await?;
        Ok(true)
    }

    /// Note in the registry that `computer` uploads an instance, or that it has
    /// nothing to upload any more. Another computer's save can drop the note.
    pub(super) async fn set_uploading(&self, id: &str, computer: &str, uploads: bool) -> Result<(), Error> {
        let mut registry = self.registry().await?;
        let before = registry.uploads.clone();
        registry.uploads.retain(|u| !u.is_by(id, computer));
        if uploads {
            registry.uploads.push(Upload { instance: id.to_string(), by: marker_of(computer) });
        }
        if registry.uploads != before { self.write_registry(&registry).await } else { Ok(()) }
    }

    /// The computers that have noted an upload of an instance which is not done.
    pub async fn uploading(&self, id: &str) -> Result<Vec<RunningMarker>, Error> {
        let uploads = match self.registry().await {
            // The next save makes it again.
            Err(Error::ParseJson(_)) => Vec::new(),
            registry => registry?.uploads,
        };
        Ok(uploads.into_iter().filter(|u| u.instance == id).map(|u| u.by).collect())
    }

    /// Put an instance into the registry, and take back that its computer is
    /// uploading it. The storage can't refuse a save based on an
    /// old registry, so this looks again after each one whether the entry stayed.
    pub(super) async fn save_entry(&self, instance: &CloudInstance) -> Result<(), Error> {
        for _ in 0..MAX_SAVES {
            let mut registry = match self.registry().await {
                // Damaged, but it can be made again from the manifests.
                Err(Error::ParseJson(_)) => self.repair().await?,
                registry => registry?,
            };
            let uploads = registry.uploads.len();
            registry.uploads.retain(|u| !u.is_by(&instance.id, &instance.synced_by));
            let is_noted = registry.uploads.len() < uploads;
            match registry.instances.iter_mut().find(|i| i.id == instance.id) {
                Some(entry) if !is_noted && (entry == instance || entry.revision > instance.revision) => return Ok(()),
                Some(entry) if entry.revision > instance.revision => {}
                Some(entry) => *entry = instance.clone(),
                None => registry.instances.push(instance.clone()),
            }
            self.write_registry(&registry).await?;
        }
        // Not lost: the manifest is there, and the next repair reads it.
        warn!("other computers keep changing the cloud registry; '{}' is added at the next repair", instance.name);
        Ok(())
    }

    /// Delete what neither the newest revision nor the one before it uses. An
    /// archive as new as the newest revision stays, as an upload may be under way.
    pub async fn clean(&self, id: &str) -> Result<(), Error> {
        let files = self.storage.list(&self.instance_folder(id).await?).await?;
        let mut revisions: Vec<u64> = files.iter().filter_map(manifest_revision).collect();
        revisions.sort_unstable_by(|a, b| b.cmp(a));
        revisions.dedup();
        // Without an earlier revision there is nothing old.
        let [newest, previous, ..] = revisions[..] else { return Ok(()) };
        let mut used = HashSet::new();
        for revision in [newest, previous] {
            for manifest in self.manifests(&files, revision).await? {
                used.extend(manifest.archives.into_iter().map(|a| a.file_id));
            }
        }
        // Old manifests go first, so that none is left without its archives.
        for file in files.iter().filter(|f| manifest_revision(f).is_some_and(|r| r < previous)) {
            self.storage.delete(&file.id).await?;
        }
        for file in &files {
            if revision_in(&file.name, ".tar.gz").is_some_and(|r| r < newest) && !used.contains(&file.id) {
                self.storage.delete(&file.id).await?;
            }
        }
        Ok(())
    }

    /// Delete what broken uploads and deletions have left, while the instance is locked.
    pub async fn remove_left_overs(&self, id: &str) -> Result<(), Error> {
        let mut all = Ok(());
        for folder in [&self.instance_folder(id).await?, &self.instances, self.storage.top()] {
            all = all.and(self.storage.remove_left_overs(folder, None).await);
        }
        all
    }

    /// Delete all revisions of an instance for good, and leave a note for the other
    /// computers, which would upload it again. Fails while one of them uploads it.
    /// Another try finishes one that broke off.
    pub async fn delete_instance(&self, id: &str, computer: &str) -> Result<(), Error> {
        let mut found = Vec::new();
        for folder in self.storage.list(&self.instances).await?.iter().filter(|folder| folder.name == id) {
            found.extend(self.storage.list(&folder.id).await?);
        }
        if newest_revision(&found).is_none() {
            // Also after a try that was complete, but whose answer was lost.
            let is_noted = found.iter().any(|f| f.name == DELETED_FILE);
            if !is_noted {
                return Err(Error::Cloud("this instance is not there any more.".into()));
            }
            // Up to 2.3.1 they were named so for every instance. They may be of this one, but
            // nobody can tell, so they do not make it fail. Each later sync tries them again.
            if let Err(e) = self.storage.remove_left_overs(&self.instances, Some("folder")).await {
                warn!("cannot remove what an older version left: {e}");
            }
            return self.storage.remove_left_overs(&self.instances, Some(id)).await;
        }
        let delete = async {
            // First, so that no other computer finds it gone without the note. In a folder of
            // its own, which counts once the older one is gone, with all its files in one step.
            let folder = self.storage.create_folder(&self.instances, id).await?;
            self.write(Target::New { folder: &folder, name: DELETED_FILE }, &marker_of(computer)).await?;
            let mut registry = match self.registry().await {
                Err(Error::ParseJson(_)) => self.repair().await?,
                registry => registry?,
            };
            registry.instances.retain(|i| i.id != id);
            registry.uploads.retain(|u| u.instance != id);
            // A repair adds it again if the rest then breaks off.
            self.write_registry(&registry).await?;
            // Listed only now, as a repeated request can have made another empty one. The
            // oldest goes last, as that is the one in use.
            for other in self.storage.list(&self.instances).await?.iter().rev() {
                if other.name == id && other.id != folder {
                    self.storage.delete(&other.id).await?;
                }
            }
            // The user is told if some of it is still there, and can try again.
            self.storage.remove_left_overs(&self.instances, Some(id)).await
        };
        self.locked(id, computer, delete).await
    }

    /// When an instance without a revision was deleted, if it was not just never uploaded.
    pub async fn deleted_at(&self, id: &str) -> Result<Option<i64>, Error> {
        let files = self.storage.list(&self.instance_folder(id).await?).await?;
        let Some(note) = files.iter().find(|f| f.name == DELETED_FILE) else { return Ok(None) };
        let marker = serde_json::from_slice::<RunningMarker>(&self.storage.read(&note.id).await?);
        // A damaged note still says that it was deleted.
        Ok(Some(marker.map_or(i64::MAX, |marker| marker.seen)))
    }

    /// The markers of the computers that run an instance, or did until a crash.
    pub async fn running(&self, id: &str) -> Result<Vec<RunningMarker>, Error> {
        let files = self.storage.list(&self.instance_folder(id).await?).await?;
        Ok(self.markers(files.iter().filter(|f| f.name.starts_with("running-"))).await)
    }

    async fn markers(&self, files: impl Iterator<Item = &CloudFile>) -> Vec<RunningMarker> {
        let mut markers = Vec::new();
        for file in files {
            // It may be deleted meanwhile, which says the same as none.
            let marker = self.storage.read(&file.id).await.and_then(|bytes| Ok(serde_json::from_slice(&bytes)?));
            match marker {
                Ok(marker) => markers.push(marker),
                Err(e) => warn!("cannot read {} in the cloud: {e}", file.name),
            }
        }
        markers
    }

    /// Say that `computer` runs an instance since now, or no longer does.
    // shortcut: not renewed while the game runs, so it stops counting after a
    // day; renew it like the local marker if longer games matter.
    pub async fn set_running(&self, id: &str, computer: &str, runs: bool) -> Result<(), Error> {
        let folder = self.instance_folder(id).await?;
        let name = running_file(computer);
        let old: Vec<CloudFile> = self.storage.list(&folder).await?.into_iter().filter(|f| f.name == name).collect();
        if runs {
            self.write(Target::New { folder: &folder, name: &name }, &marker_of(computer)).await?;
        }
        for file in old {
            self.storage.delete(&file.id).await?;
        }
        Ok(())
    }

    /// Save that an instance was played for `play_ms` on `computer`, unless the cloud knows of
    /// that or more, and return how long it was played on each computer before.
    pub(super) async fn share_play_time(&self, id: &str, computer: &str, play_ms: Option<u64>) -> Result<BTreeMap<String, u64>, Error> {
        let folder = self.instance_folder(id).await?;
        let own_name = format!("played-{computer}.json");
        let files = self.storage.list(&folder).await?;
        let mut played = BTreeMap::new();
        for file in files.iter().filter(|f| f.name.starts_with("played-")) {
            match serde_json::from_slice::<PlayedOn>(&self.storage.read(&file.id).await?) {
                Ok(on) => {
                    let known = played.entry(on.computer).or_default();
                    *known = on.play_ms.max(*known);
                }
                Err(e) => warn!("cannot read {} in the cloud: {e}", file.name),
            }
        }
        if let Some(play_ms) = play_ms.filter(|ms| Some(ms) > played.get(computer)) {
            let target = match files.iter().find(|f| f.name == own_name) {
                Some(file) => Target::Replace(&file.id),
                None => Target::New { folder: &folder, name: &own_name },
            };
            self.write(target, &PlayedOn { computer: computer.to_string(), play_ms }).await?;
        }
        Ok(played)
    }

    async fn read<T: DeserializeOwned + Versioned>(&self, id: &str) -> Result<T, Error> {
        let bytes = self.storage.read(id).await?;
        // First, as the rest of a newer format may not be readable.
        if serde_json::from_slice::<FormatOnly>(&bytes)?.format > T::FORMAT {
            return Err(Error::Cloud("a newer version of the launcher made these files. Update this launcher to sync.".into()));
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    async fn write<T: Serialize>(&self, target: Target<'_>, value: &T) -> Result<String, Error> {
        let bytes = serde_json::to_vec_pretty(value)?;
        let (size, sha1) = (bytes.len() as u64, sha1_hex(&bytes));
        self.storage.upload(target, &mut Cursor::new(bytes), size, &sha1, |_| {}).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::fake::FakeDrive;
    use yaminabe_launcher_shared::datamodels::ModLoader;

    fn instance(id: &str, revision: u64) -> CloudInstance {
        CloudInstance {
            id: id.into(),
            name: format!("Pack {id}"),
            game_version: "1.20.1".into(),
            mod_loader: ModLoader::Forge,
            folders: vec!["saves".into()],
            revision,
            synced_at: 1,
            synced_by: "DESKTOP".into(),
        }
    }

    /// Upload one archive for `path` and return how a manifest names it.
    async fn archive(fake: &FakeDrive, cloud: &CloudFolder<'_>, id: &str, path: &str, revision: u64) -> ArchiveRef {
        let folder = cloud.instance_folder(id).await.unwrap();
        let file_id = fake.add(&folder, &archive_name(path, revision), b"x");
        ArchiveRef { path: path.into(), file_id, size: 1, sha1: sha1_hex(b"x") }
    }

    #[tokio::test]
    async fn a_published_revision_is_found_again() {
        let fake = FakeDrive::start().await;
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        assert!(cloud.registry().await.unwrap().instances.is_empty());
        assert!(cloud.newest("1").await.unwrap().is_empty());

        let first = Manifest::new(instance("1", 1), vec![archive(&fake, &cloud, "1", "saves", 1).await]);
        assert!(cloud.publish(&first).await.unwrap());
        assert!(cloud.publish(&Manifest::new(instance("2", 1), vec![])).await.unwrap());
        let second = Manifest::new(instance("1", 2), first.archives.clone());
        assert!(cloud.publish(&second).await.unwrap());

        // Another computer opens the same folder instead of making its own.
        let other = CloudFolder::open(&fake.drive).await.unwrap();
        assert_eq!(other.registry().await.unwrap().instances, [instance("1", 2), instance("2", 1)]);
        assert_eq!(other.newest("1").await.unwrap(), [second]);
        assert_eq!(fake.names().iter().filter(|n| *n == REGISTRY_FILE).count(), 1);
    }

    #[tokio::test]
    async fn a_revision_that_is_not_the_newest_is_a_conflict() {
        let fake = FakeDrive::start().await;
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        for revision in [6, 7] {
            assert!(cloud.publish(&Manifest::new(instance("1", revision), vec![])).await.unwrap());
        }
        for behind in [6, 7] {
            assert!(!cloud.publish(&Manifest::new(instance("1", behind), vec![])).await.unwrap());
        }
        assert_eq!(fake.names().iter().filter(|n| n.starts_with("manifest-")).count(), 2);
    }

    #[tokio::test]
    async fn two_uploads_at_once_are_both_kept() {
        let fake = FakeDrive::start().await;
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        let folder = cloud.instance_folder("1").await.unwrap();
        // The other computer's manifest arrives between this one's look and upload.
        let theirs = Manifest::new(CloudInstance { synced_by: "LAPTOP".into(), ..instance("1", 1) }, vec![]);
        fake.add_before_next_upload(&folder, "manifest-1.json", &serde_json::to_vec(&theirs).unwrap());
        let ours = Manifest::new(instance("1", 1), vec![]);
        assert!(!cloud.publish(&ours).await.unwrap());
        assert_eq!(cloud.newest("1").await.unwrap(), [theirs, ours]);
    }

    #[tokio::test]
    async fn an_entry_another_computer_overwrote_is_saved_again() {
        let fake = FakeDrive::start().await;
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        cloud.save_entry(&instance("1", 1)).await.unwrap();
        // Saved over ours right after it, from a registry without it.
        let theirs = serde_json::to_vec(&Registry::new(vec![instance("1", 1), instance("3", 1)])).unwrap();
        fake.overwrite_after_next_upload(REGISTRY_FILE, &theirs);
        cloud.save_entry(&instance("2", 1)).await.unwrap();
        let ids: Vec<String> = cloud.registry().await.unwrap().instances.into_iter().map(|i| i.id).collect();
        assert_eq!(ids, ["1", "3", "2"]);
    }

    #[tokio::test]
    async fn a_repair_follows_the_manifests() {
        let fake = FakeDrive::start().await;
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        assert!(cloud.publish(&Manifest::new(instance("1", 2), vec![])).await.unwrap());
        assert!(cloud.publish(&Manifest::new(instance("2", 1), vec![])).await.unwrap());
        // An upload that has not got to its manifest yet does not count.
        archive(&fake, &cloud, "3", "saves", 1).await;

        for broken in [&br#"{"format":1,"instances":[]}"#[..], b"cut off"] {
            fake.overwrite(REGISTRY_FILE, broken);
            assert_eq!(cloud.repair().await.unwrap().instances, [instance("1", 2), instance("2", 1)]);
            assert_eq!(cloud.registry().await.unwrap().instances.len(), 2);
        }
        // A save makes a damaged one again too.
        fake.overwrite(REGISTRY_FILE, b"cut off");
        assert!(cloud.publish(&Manifest::new(instance("2", 2), vec![])).await.unwrap());
        assert_eq!(cloud.registry().await.unwrap().instances, [instance("1", 2), instance("2", 2)]);
        // The user deleted the folder in Google Drive.
        fake.drive.delete(&cloud.instance_folder("1").await.unwrap()).await.unwrap();
        assert_eq!(cloud.repair().await.unwrap().instances, [instance("2", 2)]);
        let before = fake.uploads();
        cloud.repair().await.unwrap();
        assert_eq!(fake.uploads(), before, "a registry that is right is not written again");
    }

    #[tokio::test]
    async fn each_computer_marks_only_its_own_game() {
        let fake = FakeDrive::start().await;
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        let computers = async || -> Vec<String> {
            cloud.running("1").await.unwrap().into_iter().map(|m| m.computer).collect()
        };
        for computer in ["DESKTOP", "LAPTOP", "DESKTOP"] {
            cloud.set_running("1", computer, true).await.unwrap();
        }
        assert_eq!(computers().await, ["LAPTOP", "DESKTOP"]);
        // Neither a revision nor something to clean away.
        assert!(cloud.newest("1").await.unwrap().is_empty());
        for revision in 1..=3 {
            assert!(cloud.publish(&Manifest::new(instance("1", revision), vec![])).await.unwrap());
        }
        cloud.clean("1").await.unwrap();
        cloud.set_running("1", "DESKTOP", false).await.unwrap();
        assert_eq!(computers().await, ["LAPTOP"]);
        fake.overwrite("running-LAPTOP.json", b"cut off");
        assert!(computers().await.is_empty());
    }

    #[tokio::test]
    async fn an_upload_is_noted_until_it_is_done() {
        let fake = FakeDrive::start().await;
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        let computers = async |id: &str| -> Vec<String> {
            cloud.uploading(id).await.unwrap().into_iter().map(|m| m.computer).collect()
        };
        for computer in ["DESKTOP", "LAPTOP", "DESKTOP"] {
            cloud.set_uploading("1", computer, true).await.unwrap();
        }
        assert!(computers("2").await.is_empty());
        assert!(cloud.publish(&Manifest::new(instance("2", 1), vec![])).await.unwrap());
        cloud.repair().await.unwrap();
        assert_eq!(computers("1").await, ["LAPTOP", "DESKTOP"], "nothing else takes it back");

        assert!(cloud.publish(&Manifest::new(instance("1", 1), vec![])).await.unwrap());
        assert_eq!(computers("1").await, ["LAPTOP"]);
        // Also where the entry itself had arrived already.
        cloud.set_uploading("1", "DESKTOP", true).await.unwrap();
        cloud.save_entry(&instance("1", 1)).await.unwrap();
        cloud.set_uploading("1", "LAPTOP", false).await.unwrap();
        assert!(computers("1").await.is_empty());
        assert_eq!(cloud.registry().await.unwrap().instances.len(), 2);
        let before = fake.uploads();
        cloud.set_uploading("1", "LAPTOP", false).await.unwrap();
        assert_eq!(fake.uploads(), before);
    }

    #[tokio::test]
    async fn only_one_computer_uploads_an_instance_at_a_time() {
        let fake = FakeDrive::start().await;
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        let upload = async |computer: &str| cloud.locked("1", computer, async { Ok(()) }).await;
        let locks = || fake.names().iter().filter(|n| n.starts_with("uploading-")).count();

        let meanwhile = cloud.locked("1", "DESKTOP", async { Ok(upload("LAPTOP").await) }).await.unwrap();
        assert!(matches!(meanwhile, Err(Error::Busy(why)) if why.contains("DESKTOP")));
        assert_eq!(locks(), 0);
        // Also a failed upload gives it free.
        assert!(cloud.locked("1", "DESKTOP", async { Err::<(), _>(Error::Cloud("full".into())) }).await.is_err());
        upload("LAPTOP").await.unwrap();

        // Left by a crash: the computer itself goes on at once, others after a while.
        let folder = cloud.instance_folder("1").await.unwrap();
        let left = |seen| serde_json::to_vec(&RunningMarker { seen, ..marker_of("DESKTOP") }).unwrap();
        fake.add(&folder, &lock_file("DESKTOP"), &left(now_ms()));
        assert!(upload("LAPTOP").await.is_err());
        fake.overwrite(&lock_file("DESKTOP"), &left(now_ms() - LOCK_LIFETIME_MS));
        upload("LAPTOP").await.unwrap();
        fake.overwrite(&lock_file("DESKTOP"), &left(now_ms()));
        upload("DESKTOP").await.unwrap();
        assert_eq!(locks(), 0);
    }

    #[tokio::test]
    async fn a_deleted_instance_leaves_only_a_note() {
        let fake = FakeDrive::start().await;
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        for id in ["1", "2"] {
            let saves = archive(&fake, &cloud, id, "saves", 1).await;
            assert!(cloud.publish(&Manifest::new(instance(id, 1), vec![saves])).await.unwrap());
        }
        cloud.set_uploading("1", "LAPTOP", true).await.unwrap();
        // Not while another computer uploads it.
        let meanwhile = cloud.locked("1", "LAPTOP", async { Ok(cloud.delete_instance("1", "DESKTOP").await) }).await.unwrap();
        assert!(matches!(meanwhile, Err(Error::Busy(_))));
        assert_eq!(cloud.newest("1").await.unwrap().len(), 1);

        cloud.delete_instance("1", "DESKTOP").await.unwrap();
        let folder = cloud.instance_folder("1").await.unwrap();
        let left: Vec<String> = fake.drive.list(&folder).await.unwrap().into_iter().map(|f| f.name).collect();
        assert_eq!(left, [DELETED_FILE]);
        assert!(cloud.uploading("1").await.unwrap().is_empty());
        assert_eq!(cloud.repair().await.unwrap().instances, [instance("2", 1)]);
        assert!(cloud.deleted_at("1").await.unwrap().is_some());
        assert!(cloud.deleted_at("2").await.unwrap().is_none());
        assert!(cloud.delete_instance("3", "DESKTOP").await.is_err(), "it was never there");
    }

    #[tokio::test]
    async fn a_deletion_that_broke_off_is_finished_by_another_try() {
        // Each upload and deletion that a whole one makes, of which the first are let through.
        for allowed in 0.. {
            let fake = FakeDrive::start().await;
            let cloud = CloudFolder::open(&fake.drive).await.unwrap();
            for revision in 1..=2 {
                let saves = archive(&fake, &cloud, "1", "saves", revision).await;
                assert!(cloud.publish(&Manifest::new(instance("1", revision), vec![saves])).await.unwrap());
            }
            fake.refuse_changes_after(allowed);
            let deleted = cloud.delete_instance("1", "DESKTOP").await;
            fake.refuse_changes_after(u32::MAX);
            match &cloud.newest("1").await.unwrap()[..] {
                [] => assert!(cloud.deleted_at("1").await.unwrap().is_some(), "{allowed}: gone without a note"),
                [newest] => {
                    assert_eq!(newest.instance.revision, 2, "{allowed}");
                    assert!(fake.drive.read(&newest.archives[0].file_id).await.is_ok(), "{allowed}");
                }
                _ => panic!("{allowed}"),
            }
            let is_whole = deleted.is_ok();
            if cloud.newest("1").await.unwrap().is_empty() {
                assert!(!fake.names().iter().any(|name| name.starts_with("saves-")), "{allowed}: archives are left");
            }
            cloud.delete_instance("1", "DESKTOP").await.unwrap();
            let folder = cloud.instance_folder("1").await.unwrap();
            let left: Vec<String> = fake.drive.list(&folder).await.unwrap().into_iter().map(|f| f.name).collect();
            assert_eq!(left, [DELETED_FILE], "{allowed}");
            assert_eq!(fake.names().iter().filter(|name| *name == "1").count(), 1, "{allowed}");
            if is_whole {
                assert!(allowed > 3);
                return;
            }
        }
    }

    #[tokio::test]
    async fn a_deletion_leaves_one_folder_if_an_answer_is_lost() {
        let fake = FakeDrive::start().await;
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        let saves = archive(&fake, &cloud, "1", "saves", 1).await;
        assert!(cloud.publish(&Manifest::new(instance("1", 1), vec![saves])).await.unwrap());
        fake.lose_answer_to_next_folder();
        cloud.delete_instance("1", "DESKTOP").await.unwrap();
        assert!(cloud.deleted_at("1").await.unwrap().is_some());
        assert_eq!(fake.names().iter().filter(|name| *name == "1").count(), 1);
    }

    #[tokio::test]
    async fn a_newer_format_is_left_alone() {
        let fake = FakeDrive::start().await;
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        cloud.save_entry(&instance("1", 1)).await.unwrap();
        fake.overwrite(REGISTRY_FILE, br#"{"format":2,"packs":{}}"#);
        let before = fake.uploads();
        for error in [cloud.registry().await.err(), cloud.repair().await.err(), cloud.save_entry(&instance("2", 1)).await.err()] {
            assert!(error.unwrap().to_string().contains("Update this launcher"));
        }
        assert_eq!(fake.uploads(), before);
    }

    #[tokio::test]
    async fn manifests_of_earlier_launchers_are_read_and_newer_ones_refused() {
        let fake = FakeDrive::start().await;
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        let folder = cloud.instance_folder("1").await.unwrap();
        let of_format = |format, revision| {
            serde_json::to_vec(&Manifest { format, ..Manifest::new(instance("1", revision), Vec::new()) }).unwrap()
        };
        assert_eq!(Manifest::new(instance("1", 1), Vec::new()).format, 2, "1.7.1 knows only 1");
        fake.add(&folder, "manifest-1.json", &of_format(1, 1));
        assert_eq!(cloud.newest("1").await.unwrap().len(), 1);
        fake.add(&folder, "manifest-2.json", &of_format(3, 2));
        assert!(cloud.newest("1").await.unwrap_err().to_string().contains("Update this launcher"));
    }

    #[tokio::test]
    async fn cleaning_keeps_the_last_two_revisions() {
        let fake = FakeDrive::start().await;
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        let mods = archive(&fake, &cloud, "1", "mods", 1).await;
        for revision in 1..=4 {
            let saves = archive(&fake, &cloud, "1", "saves", revision).await;
            assert!(cloud.publish(&Manifest::new(instance("1", revision), vec![mods.clone(), saves])).await.unwrap());
        }
        // Left by an upload that broke off, and by one that is under way.
        archive(&fake, &cloud, "1", "config", 2).await;
        archive(&fake, &cloud, "1", "config", 5).await;
        let folder = cloud.instance_folder("1").await.unwrap();
        fake.add(&folder, "my notes.txt", b"");

        cloud.clean("1").await.unwrap();
        let mut left: Vec<String> = fake.drive.list(&folder).await.unwrap().into_iter().map(|f| f.name).collect();
        left.sort();
        assert_eq!(left, [
            "config-5.tar.gz", "manifest-3.json", "manifest-4.json", "mods-1.tar.gz", "my notes.txt",
            "saves-3.tar.gz", "saves-4.tar.gz",
        ]);
    }
}
