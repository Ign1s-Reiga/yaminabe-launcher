use std::fs;
use std::path::PathBuf;

use yaminabe_launcher_shared::datamodels::InstanceMeta;
use yaminabe_launcher_shared::datamodels::{DownloadSource, NetworkLevel, SandboxSettings, SyncFolder};
use super::folders::{DEFAULT_FOLDERS, OLD_DEFAULT_FOLDERS};
use super::swap::{BACKUP_DIR, READY_DIR, STAGING_DIR, SWAP_FILE, Swap};
use super::*;
use crate::cloud::fake::{FakeDrive, serve_webdav};
use crate::cloud::folder::LocalFolder;
use crate::cloud::registry::CloudFolder;
use crate::cloud::storage::{OWN_FOLDER, Storage};
use crate::commands::instance::LAUNCHER_DIR;
use crate::json::write_json;

/// A computer's folder of the instance "1", removed when dropped.
struct Computer(PathBuf);

impl Drop for Computer {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

impl Computer {
    fn new(test: &str, name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("yaminabe-sync-{test}-{name}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let computer = Computer(dir);
        computer.set_meta(|_| {});
        computer
    }

    fn set_meta(&self, change: impl FnOnce(&mut InstanceMeta)) {
        let file = instance_meta_file(&self.0);
        let mut meta = read_json(&file)
            .unwrap_or_else(|_| InstanceMeta { id: "1".into(), name: "Pack".into(), ..Default::default() });
        change(&mut meta);
        write_json(file, &meta).unwrap();
    }

    fn meta(&self) -> InstanceMeta {
        read_json(instance_meta_file(&self.0)).unwrap()
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.0.join(path)).ok()
    }

    fn backup(&self, path: &str) -> Option<String> {
        self.read(&format!("{LAUNCHER_DIR}/{BACKUP_DIR}/{path}"))
    }

    async fn try_sync(&self, fake: &impl AsRef<Storage>, keep: Option<SyncChoice>) -> Result<SyncOutcome, Error> {
        self.run_sync(fake, keep, false).await
    }

    async fn run_sync(&self, fake: &impl AsRef<Storage>, keep: Option<SyncChoice>, launching: bool) -> Result<SyncOutcome, Error> {
        let cloud = CloudFolder::open(fake.as_ref()).await?;
        let transfer = Transfer { cloud: &cloud, dir: &self.0, report: &|_| {} };
        let outcome = SyncRun { transfer, excluded: &[], keep: keep.as_ref(), launching }.run().await;
        for left in [STAGING_DIR, READY_DIR] {
            assert!(!self.0.join(LAUNCHER_DIR).join(left).exists(), "{left} is left");
        }
        outcome
    }

    async fn sync(&self, fake: &impl AsRef<Storage>) -> SyncOutcome {
        self.try_sync(fake, None).await.unwrap()
    }

    /// Sync with a conflict, and keep what this computer has.
    async fn keep_here(&self, fake: &impl AsRef<Storage>, launching: bool) -> SyncOutcome {
        let SyncOutcome::Conflict(cloud) = self.run_sync(fake, None, launching).await.unwrap() else { panic!("no conflict") };
        self.run_sync(fake, Some(SyncChoice::Here(cloud)), launching).await.unwrap()
    }

    /// Sync with a conflict, and take the cloud's only other revision.
    async fn take_cloud(&self, fake: &impl AsRef<Storage>) -> SyncOutcome {
        let SyncOutcome::Conflict(cloud) = self.sync(fake).await else { panic!("no conflict") };
        let [theirs] = &cloud[..] else { panic!("{} choices", cloud.len()) };
        self.try_sync(fake, Some(SyncChoice::Cloud(theirs.clone()))).await.unwrap()
    }
}

#[tokio::test]
async fn an_answer_is_not_awaited_for_ever() {
    let never = std::future::pending::<Result<(), Error>>();
    assert!(matches!(answer_within(Duration::from_millis(1), never).await, Err(Error::Cloud(_))));
    let soon = async {
        tokio::time::sleep(Duration::from_millis(5)).await;
        Ok(())
    };
    assert!(answer_within(Duration::MAX, soon).await.is_ok());
}

async fn download_new(cloud: &CloudFolder<'_>, id: &str, to: &Computer) -> Result<(), Error> {
    let transfer = Transfer { cloud, dir: &to.0, report: &|_| {} };
    let (manifest, _) = transfer.find_new(id).await?;
    let own = InstanceMeta { id: id.into(), ram_mb: 2048, ..Default::default() };
    transfer.download_new(&manifest, own, PackState::Complete).await
}

/// Two computers that have the same revision.
async fn in_step(test: &str, fake: &impl AsRef<Storage>) -> (Computer, Computer) {
    let (desktop, laptop) = (Computer::new(test, "desktop"), Computer::new(test, "laptop"));
    desktop.write("saves/World/level.dat", "day 1");
    desktop.write("mods/a.jar", "a");
    desktop.write("logs/latest.log", "log");
    assert_eq!(desktop.sync(fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.take_cloud(fake).await, SyncOutcome::Downloaded);
    assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "day 1");
    assert_eq!(laptop.read("logs/latest.log"), None);
    (desktop, laptop)
}

#[tokio::test]
async fn a_change_goes_from_one_computer_to_the_other() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("one-way", &fake).await;
    let before = fake.uploads();
    for computer in [&desktop, &laptop] {
        assert_eq!(computer.sync(&fake).await, SyncOutcome::UpToDate);
    }
    assert_eq!(fake.uploads(), before);

    desktop.write("saves/World/level.dat", "day 2");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    // Only the lock, the changed folder, the manifest, and twice the registry.
    assert_eq!(fake.uploads(), before + 5);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "day 2");
    assert_eq!(laptop.backup("saves/World/level.dat").unwrap(), "day 1");

    // Deleting is a change too, and the other computer keeps a backup.
    fs::remove_dir_all(laptop.0.join("mods")).unwrap();
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Downloaded);
    assert!(!desktop.0.join("mods").exists());
    assert_eq!(desktop.backup("mods/a.jar").unwrap(), "a");
    assert_eq!(desktop.read("logs/latest.log").unwrap(), "log");
}

#[tokio::test]
async fn two_changed_sides_wait_for_the_user() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("conflict", &fake).await;
    desktop.write("saves/World/level.dat", "desktop");
    laptop.write("saves/World/level.dat", "laptop!");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    let before = fake.uploads();
    assert!(matches!(laptop.sync(&fake).await, SyncOutcome::Conflict(cloud) if cloud.len() == 1));
    assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "laptop!");
    assert_eq!(fake.uploads(), before);

    assert_eq!(laptop.keep_here(&fake, false).await, SyncOutcome::Uploaded);
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(desktop.read("saves/World/level.dat").unwrap(), "laptop!");

    desktop.write("saves/World/level.dat", "desktop 2");
    laptop.write("saves/World/level.dat", "laptop 2");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.take_cloud(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "desktop 2");
    assert_eq!(laptop.backup("saves/World/level.dat").unwrap(), "laptop 2");
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);
}

#[tokio::test]
async fn an_upload_after_the_question_is_asked_about_again() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("asked-again", &fake).await;
    desktop.write("saves/World/level.dat", "day 2");
    laptop.write("saves/World/level.dat", "laptop!");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    let SyncOutcome::Conflict(shown) = laptop.sync(&fake).await else { panic!("no conflict") };
    desktop.write("saves/World/level.dat", "day 3 of the desktop");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);

    let before = fake.uploads();
    let again = laptop.try_sync(&fake, Some(SyncChoice::Here(shown.clone()))).await.unwrap();
    assert!(matches!(&again, SyncOutcome::Conflict(newer) if newer.len() == 1 && *newer != shown), "{again:?}");
    assert_eq!(fake.uploads(), before);
    assert_eq!(laptop.keep_here(&fake, false).await, SyncOutcome::Uploaded);
}

#[tokio::test]
async fn a_launch_downloads_but_leaves_uploads_for_later() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("launch", &fake).await;
    desktop.write("saves/World/level.dat", "day 2");
    let before = fake.uploads();
    assert_eq!(desktop.run_sync(&fake, None, true).await.unwrap(), SyncOutcome::UpToDate);
    assert_eq!(fake.uploads(), before);
    // The change is still known after the game.
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.run_sync(&fake, None, true).await.unwrap(), SyncOutcome::Downloaded);
    assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "day 2");

    desktop.write("saves/World/level.dat", "desktop");
    laptop.write("saves/World/level.dat", "laptop!");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.keep_here(&fake, true).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.run_sync(&fake, None, true).await.unwrap(), SyncOutcome::UpToDate);
}

#[tokio::test]
async fn uploads_at_once_are_settled_by_one_choice() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("at-once", &fake).await;
    desktop.write("saves/World/level.dat", "desktop");
    laptop.write("saves/World/level.dat", "laptop!");
    let cloud = CloudFolder::open(&fake.drive).await.unwrap();
    let folder = cloud.instance_folder("1").await.unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    let theirs = cloud.newest("1").await.unwrap().remove(0);
    // As if the laptop had looked before the desktop's manifest was there.
    let state = SyncState::load(&laptop.0).unwrap();
    let paths = state.folders_of(&laptop.meta(), &[]).paths();
    let current = Fingerprints::of(&laptop.0, &paths, true).unwrap();
    let old = [state.synced.clone().unwrap().manifest];
    let local = Local { meta: laptop.meta(), state, current };
    let transfer = Transfer { cloud: &cloud, dir: &laptop.0, report: &|_| {} };
    let ours = transfer.upload(&local, &old).await.unwrap();
    fake.add(&folder, "manifest-2.json", &serde_json::to_vec(&ours.manifest).unwrap());
    SyncState { publishing: Some(ours), ..local.state }.save(&laptop.0).unwrap();

    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Conflict(vec![theirs.instance]));
    assert!(matches!(desktop.sync(&fake).await, SyncOutcome::Conflict(cloud) if cloud.len() == 1));
    // The download counts, also if the choice does not reach the cloud.
    fake.refuse_uploads_after(0);
    assert_eq!(laptop.take_cloud(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "desktop");
    assert_eq!(cloud.newest("1").await.unwrap().len(), 2);
    fake.refuse_uploads_after(u32::MAX);
    assert_eq!(laptop.keep_here(&fake, false).await, SyncOutcome::Uploaded);
    assert_eq!(cloud.newest("1").await.unwrap().len(), 1);
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
}

#[tokio::test]
async fn a_chosen_version_of_an_older_launcher_is_published_in_the_new_format() {
    let fake = FakeDrive::start().await;
    let (_desktop, laptop) = in_step("old-format", &fake).await;
    let cloud = CloudFolder::open(&fake.drive).await.unwrap();
    let text = serde_json::to_string(&cloud.newest("1").await.unwrap()[0]).unwrap();
    let old: Manifest = serde_json::from_str(&text.replace("\"format\":2", "\"format\":1")).unwrap();
    let transfer = Transfer { cloud: &cloud, dir: &laptop.0, report: &|_| {} };
    let run = SyncRun { transfer, excluded: &[], keep: None, launching: false };
    let state = SyncState::load(&laptop.0).unwrap();
    let local = Local { meta: laptop.meta(), state, current: Fingerprints::default() };
    run.download(&local, &old, true).await.unwrap();

    let [newest] = &cloud.newest("1").await.unwrap()[..] else { panic!("not the only one") };
    assert_eq!(newest.instance.revision, old.instance.revision + 1);
    assert!(serde_json::to_string(newest).unwrap().contains("\"format\":2"));
}

#[tokio::test]
async fn an_upload_that_breaks_off_does_not_count() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("broken", &fake).await;
    desktop.write("saves/World/level.dat", "day 2");
    desktop.write("config/a.toml", "a");
    for allowed in 0..5 {
        fake.refuse_uploads_after(allowed);
        assert!(desktop.try_sync(&fake, None).await.is_err(), "{allowed}");
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate, "{allowed}");
    }
    // The manifest arrives, but the registry does not: no conflict with itself.
    fake.refuse_uploads_after(5);
    assert!(desktop.try_sync(&fake, None).await.is_err());
    fake.refuse_uploads_after(u32::MAX);
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
    let cloud = CloudFolder::open(&fake.drive).await.unwrap();
    assert_eq!(cloud.registry().await.unwrap().instances[0].revision, 2);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(laptop.read("config/a.toml").unwrap(), "a");

    // Also if the other computer uploads before this one looks again.
    desktop.write("saves/World/level.dat", "day 3 of the desktop");
    fake.refuse_uploads_after(4);
    assert!(desktop.try_sync(&fake, None).await.is_err());
    fake.refuse_uploads_after(u32::MAX);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
    laptop.write("saves/World/level.dat", "day 4");
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(desktop.read("saves/World/level.dat").unwrap(), "day 4");
}

#[tokio::test]
async fn a_download_that_fails_changes_nothing() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("bad-download", &fake).await;
    desktop.write("saves/World/level.dat", "day 2");
    desktop.write("mods/a.jar", "b");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    let size = fake.size("saves-2.tar.gz");
    fake.overwrite("saves-2.tar.gz", &vec![0; size]);
    assert!(matches!(laptop.try_sync(&fake, None).await, Err(Error::ChecksumMismatch { .. })));
    assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "day 1");
    assert_eq!(laptop.read("mods/a.jar").unwrap(), "a");
}

#[tokio::test]
async fn play_time_of_all_computers_adds_up() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("play-time", &fake).await;
    let cloud = CloudFolder::open(&fake.drive).await.unwrap();
    let share = async |computer: &Computer, name: &str| {
        let transfer = Transfer { cloud: &cloud, dir: &computer.0, report: &|_| {} };
        transfer.share_play_time(name).await.unwrap();
        computer.meta().play_ms()
    };
    desktop.set_meta(|m| m.played = [("DESKTOP".into(), 30)].into());
    laptop.set_meta(|m| m.played = [("LAPTOP".into(), 50)].into());
    assert_eq!(share(&desktop, "DESKTOP").await, 30);
    assert_eq!(share(&laptop, "LAPTOP").await, 80);
    assert_eq!(share(&desktop, "DESKTOP").await, 80);
    // Played again, also without a change of anything that is synced.
    desktop.set_meta(|m| *m.played.get_mut("DESKTOP").unwrap() += 5);
    assert_eq!(share(&desktop, "DESKTOP").await, 85);
    assert_eq!(share(&laptop, "LAPTOP").await, 85);
    let uploads = fake.uploads();
    assert_eq!(share(&laptop, "LAPTOP").await, 85);
    assert_eq!(fake.uploads(), uploads, "nothing new to tell");
    // Under an ID that could not be kept.
    laptop.set_meta(|m| { m.played.insert("LAPTOP-lost".into(), 7); });
    assert_eq!(share(&laptop, "LAPTOP").await, 92);
    assert_eq!(share(&desktop, "DESKTOP").await, 92);
    for computer in [&desktop, &laptop] {
        assert_eq!(computer.sync(&fake).await, SyncOutcome::UpToDate);
    }
}

#[tokio::test]
async fn settings_of_one_computer_stay_there() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("own-settings", &fake).await;
    laptop.set_meta(|m| (m.ram_mb, m.jre_path) = (2048, "C:/laptop/java.exe".into()));
    laptop.write(".launcher/running-LAPTOP.json", "{}");
    // As by a launch that failed before the game.
    laptop.set_meta(|m| (m.last_played, m.played) = (Some(5), [("LAPTOP".into(), 50)].into()));
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);
    desktop.set_meta(|m| (m.description, m.last_played, m.played) = ("new".into(), Some(3), [("DESKTOP".into(), 30)].into()));
    desktop.write(".launcher/modlist.json", "[]");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
    let meta = laptop.meta();
    assert_eq!((meta.description.as_str(), meta.ram_mb, meta.jre_path.as_str()), ("new", 2048, "C:/laptop/java.exe"));
    assert_eq!((meta.last_played, meta.play_ms()), (Some(5), 80), "the later one, and both added up");
    assert_eq!(laptop.read(".launcher/modlist.json").unwrap(), "[]");
    assert!(laptop.0.join(".launcher/running-LAPTOP.json").exists());
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);

    fs::remove_file(desktop.0.join(".launcher/modlist.json")).unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(laptop.read(".launcher/modlist.json"), None);
}

#[tokio::test]
async fn a_folder_new_to_the_sync_does_not_replace_one_unasked() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("choice", &fake).await;
    let choose = |computer: &Computer, folders: &[&str]| {
        SyncState::save_settings(&computer.0, None, Some(folders.iter().map(|f| f.to_string()).collect())).unwrap();
    };
    laptop.write("screenshots/1.png", "laptop");
    desktop.write("screenshots/1.png", "desktop");
    choose(&desktop, &["saves", "screenshots"]);
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.take_cloud(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(laptop.backup("screenshots/1.png").unwrap(), "laptop");
    // Mods are no longer synced, which leaves those of each computer alone.
    assert_eq!(laptop.read("mods/a.jar").unwrap(), "a");
    assert_eq!(SyncState::load(&laptop.0).unwrap().folders.unwrap()[..], ["saves", "screenshots"]);
}

#[tokio::test]
async fn a_deleted_cloud_copy_is_uploaded_again() {
    let fake = FakeDrive::start().await;
    let (desktop, _laptop) = in_step("deleted", &fake).await;
    let cloud = CloudFolder::open(&fake.drive).await.unwrap();
    fake.drive.delete(&cloud.instance_folder("1").await.unwrap()).await.unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    let [manifest] = &cloud.newest("1").await.unwrap()[..] else { panic!("no single revision") };
    assert_eq!(manifest.archives.len(), 3);
    for archive in &manifest.archives {
        assert!(fake.drive.read(&archive.file_id).await.is_ok(), "{}", archive.path);
    }
}

/// As after 1.7.5 moved the cloud's files, where the old numbers mean nothing.
#[tokio::test]
async fn a_copy_deleted_with_the_launcher_stays_deleted() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("removed", &fake).await;
    let enabled = |computer: &Computer| SyncState::settings(&computer.0, true, &[]).unwrap().enabled;
    let cloud = CloudFolder::open(&fake.drive).await.unwrap();
    cloud.delete_instance("1", "DESKTOP").await.unwrap();
    SyncState::stop_in(&desktop.0).unwrap();
    assert!(!enabled(&desktop));

    laptop.write("saves/World/level.dat", "day 2");
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Removed);
    assert!(!enabled(&laptop));
    assert!(cloud.newest("1").await.unwrap().is_empty());
    assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "day 2", "its files stay");

    // Switched on again by the user.
    SyncState::save_settings(&desktop.0, Some(true), None).unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
    SyncState::save_settings(&laptop.0, Some(true), None).unwrap();
    assert!(matches!(laptop.sync(&fake).await, SyncOutcome::Conflict(_)), "asks before it replaces anything");
}

#[tokio::test]
async fn a_sync_switched_on_after_the_deletion_stays_on() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("on-again", &fake).await;
    let cloud = CloudFolder::open(&fake.drive).await.unwrap();
    let switch = |computer: &Computer, on| SyncState::save_settings(&computer.0, Some(on), None).unwrap();
    switch(&laptop, false);
    cloud.delete_instance("1", "DESKTOP").await.unwrap();
    switch(&laptop, true);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Uploaded);
    assert!(SyncState::settings(&laptop.0, false, &[]).unwrap().enabled);

    // One deleted later still counts.
    cloud.delete_instance("1", "DESKTOP").await.unwrap();
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Removed);
    switch(&desktop, true);
    switch(&desktop, false);
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Removed, "it was switched off again");

    // Switched on before the deletion, but not synced in between.
    switch(&laptop, true);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Uploaded);
    switch(&laptop, false);
    switch(&laptop, true);
    cloud.delete_instance("1", "DESKTOP").await.unwrap();
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Removed);
}

#[tokio::test]
async fn a_clock_that_is_ahead_brings_no_deleted_copy_back() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("clock-ahead", &fake).await;
    let cloud = CloudFolder::open(&fake.drive).await.unwrap();
    let switch_on_ahead = |computer: &Computer| {
        let mut state = SyncState::load(&computer.0).unwrap();
        state.enabled = Some(true);
        state.switched_on_at = Some(now_ms() + 3_600_000);
        state.save(&computer.0).unwrap();
    };
    // One finds the copy that is there, the other makes a new one.
    switch_on_ahead(&desktop);
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
    cloud.delete_instance("1", "LAPTOP").await.unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Removed);
    switch_on_ahead(&laptop);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Uploaded);
    cloud.delete_instance("1", "DESKTOP").await.unwrap();
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Removed);
}

#[tokio::test]
async fn a_revision_of_another_cloud_does_not_count() {
    let (before, now) = (FakeDrive::start().await, FakeDrive::start().await);
    let (desktop, laptop) = in_step("other-cloud", &before).await;
    desktop.write("saves/World/level.dat", "day 9");
    assert_eq!(desktop.sync(&before).await, SyncOutcome::Uploaded);
    for computer in [&desktop, &laptop] {
        SyncState { cloud: None, ..SyncState::load(&computer.0).unwrap() }.save(&computer.0).unwrap();
    }
    // Without a note of the cloud, one that holds the revision is the right one.
    assert_eq!(desktop.sync(&before).await, SyncOutcome::UpToDate);
    assert!(SyncState::load(&desktop.0).unwrap().cloud.is_some());

    // The two in memory give the same IDs, which Google does not.
    SyncState { cloud: Some("before".into()), ..SyncState::load(&desktop.0).unwrap() }.save(&desktop.0).unwrap();
    laptop.write("saves/World/level.dat", "day 2");
    assert_eq!(laptop.sync(&now).await, SyncOutcome::Uploaded);
    let cloud = CloudFolder::open(&now.drive).await.unwrap();
    let there = cloud.registry().await.unwrap().instances.remove(0);
    assert!(SyncState::load(&desktop.0).unwrap().is_behind(cloud.id(), &there), "although its number is lower");
    assert!(!SyncState::load(&laptop.0).unwrap().is_behind(cloud.id(), &there));
    for day in ["day 3 ", "day 4  "] {
        laptop.write("saves/World/level.dat", day);
        assert_eq!(laptop.sync(&now).await, SyncOutcome::Uploaded);
    }
    assert!(matches!(desktop.sync(&now).await, SyncOutcome::Conflict(_)), "the older world has the higher number");
    assert_eq!(desktop.read("saves/World/level.dat").unwrap(), "day 9");
    assert_eq!(SyncState::settings(&desktop.0, true, &[]).unwrap().last, None);
}

/// Stop the swap after each of its steps, as a crash would, and finish it.
#[test]
fn a_swap_cut_short_is_finished() {
    for done in 0..=7 {
        let computer = Computer::new("swap", &done.to_string());
        computer.write("saves/level.dat", "old");
        computer.write("mods/a.jar", "old");
        computer.write(".launcher/sync-backup/saves/level.dat", "older");
        let ready = format!("{LAUNCHER_DIR}/{READY_DIR}");
        computer.write(&format!("{ready}/new/saves/level.dat"), "new");
        write_json(SyncState::file(&computer.0.join(&ready).join("new")), &SyncState::default()).unwrap();
        let swap = Swap { replaced: vec!["saves".into()], removed: vec!["mods".into()] };
        write_json(computer.0.join(&ready).join(SWAP_FILE), &swap).unwrap();
        let staging = format!("{LAUNCHER_DIR}/{STAGING_DIR}");
        let steps = [
            ("mods", format!("{ready}/old/mods")),
            ("saves", format!("{ready}/old/saves")),
            (&format!("{ready}/new/saves"), "saves".into()),
            (&format!("{ready}/new/{}", SyncState::path()), SyncState::path()),
            (&ready, staging.clone()),
            (".launcher/sync-backup", "gone".into()),
            (&format!("{staging}/old"), ".launcher/sync-backup".into()),
        ];
        for (from, to) in &steps[..done] {
            fs::create_dir_all(computer.0.join(to).parent().unwrap()).unwrap();
            fs::rename(computer.0.join(from), computer.0.join(to)).unwrap();
        }
        for _ in 0..2 {
            finish_swap(&computer.0).unwrap();
            assert_eq!(computer.read("saves/level.dat").unwrap(), "new", "{done}");
            assert!(!computer.0.join("mods").exists(), "{done}");
            assert_eq!(computer.backup("saves/level.dat").unwrap(), "old", "{done}");
            assert_eq!(computer.backup("mods/a.jar").unwrap(), "old", "{done}");
            assert!(SyncState::file(&computer.0).exists(), "{done}");
            assert!(!computer.0.join(&ready).exists() && !computer.0.join(&staging).exists(), "{done}");
        }
    }
}

#[test]
fn a_swap_that_fails_is_undone() {
    let computer = Computer::new("undo", "desktop");
    for path in ["config/a", "saves/a", "options.txt", "mods/a", ".launcher/sync-backup/x"] {
        computer.write(path, "old");
    }
    let ready = format!("{LAUNCHER_DIR}/{READY_DIR}");
    for path in ["saves/a", "shaderpacks/a", "options.txt", "mods/a"] {
        computer.write(&format!("{ready}/new/{path}"), "new");
    }
    // In the way of the last folder, like a file that a program has open.
    computer.write(&format!("{ready}/old/mods/blocked"), "");
    let replaced = ["saves", "shaderpacks", "options.txt", "mods"].map(String::from).into();
    write_json(computer.0.join(&ready).join(SWAP_FILE), &Swap { replaced, removed: vec!["config".into()] }).unwrap();

    assert!(finish_swap(&computer.0).is_err());
    // What the user changes now is not overwritten later.
    computer.write("mods/b", "mine");
    finish_swap(&computer.0).unwrap();
    for path in ["config/a", "saves/a", "options.txt", "mods/a"] {
        assert_eq!(computer.read(path).unwrap(), "old", "{path}");
    }
    assert_eq!(computer.read("mods/b").unwrap(), "mine");
    assert!(!computer.0.join("shaderpacks").exists() && !computer.0.join(&ready).exists());
    assert_eq!(computer.backup("x").unwrap(), "old");
}

#[tokio::test]
async fn the_choice_of_folders_is_kept_and_no_change_by_itself() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("settings", &fake).await;
    desktop.write("screenshots/1.png", "12345");
    let names = |computer: &Computer, chosen: bool| -> Vec<String> {
        let folders = SyncState::settings(&computer.0, false, &[]).unwrap().folders;
        folders.into_iter().filter(|f| f.chosen == chosen).map(|f| f.name).collect()
    };
    assert_eq!(names(&desktop, true), DEFAULT_FOLDERS);
    assert!(names(&desktop, false).is_empty(), "neither the logs nor the launcher's folder");
    let sizes: Vec<Option<u64>> = SyncState::settings(&desktop.0, false, &[]).unwrap().folders.iter().map(|f| f.size).collect();
    assert_eq!(sizes, [Some(5), Some(1), None, None, None, Some(5), None, None]);

    // On without a choice only through the setting for all instances.
    let enabled = |all| SyncState::settings(&desktop.0, all, &[]).unwrap().enabled;
    assert_eq!((enabled(false), enabled(true)), (false, true));
    SyncState::save_settings(&desktop.0, Some(false), None).unwrap();
    assert!(!enabled(true));

    // The same folders in another order are the same choice.
    let mut folders = names(&desktop, true);
    folders.reverse();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    SyncState::save_settings(&desktop.0, Some(true), Some(folders)).unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
    assert!(SyncState::save_settings(&desktop.0, None, Some(vec!["../saves".into()])).is_err());

    SyncState::save_settings(&desktop.0, None, Some(vec!["screenshots".into(), "saves".into()])).unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    SyncState::save_settings(&laptop.0, Some(true), None).unwrap();
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(names(&laptop, true), ["saves", "screenshots"]);
    assert!(SyncState::settings(&laptop.0, false, &[]).unwrap().enabled, "a download keeps the switch");
}

#[tokio::test]
async fn only_chosen_folders_are_synced() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("others", &fake).await;
    for path in ["kubejs/a.js", "Logs/x.log", "instance.json", "hs_err_pid1.log"] {
        desktop.write(path, "12345");
    }
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
    let offered: Vec<String> = SyncState::settings(&desktop.0, false, &[]).unwrap().folders.into_iter().map(|f| f.name).collect();
    assert_eq!(offered, [&DEFAULT_FOLDERS[..7], &["kubejs", OTHER_FILES]].concat());

    SyncState::save_settings(&desktop.0, None, Some(vec!["saves".into(), "kubejs".into()])).unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(laptop.read("kubejs/a.js").unwrap(), "12345");

    // Another case is no change on a system that ignores it.
    if cfg!(windows) {
        fs::rename(desktop.0.join("kubejs"), desktop.0.join("KubeJS")).unwrap();
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
        assert_eq!(SyncState::settings(&desktop.0, false, &[]).unwrap().folders.len(), offered.len());
    }
}

#[test]
fn the_launchers_exclusions_count_until_the_user_chooses() {
    let computer = Computer::new("excluded", "desktop");
    let excluded = ["Screenshots".to_string(), "mods".into()];
    let chosen = || -> Vec<String> {
        let folders = SyncState::settings(&computer.0, false, &excluded).unwrap().folders;
        folders.into_iter().filter(|f| f.chosen).map(|f| f.name).collect()
    };
    SyncState::save_settings(&computer.0, Some(true), None).unwrap();
    assert_eq!(chosen(), ["saves", "config", "resourcepacks", "shaderpacks", "options.txt", OTHER_FILES]);
    SyncState::save_settings(&computer.0, None, Some(vec!["mods".into()])).unwrap();
    assert_eq!(chosen(), ["mods"]);
}

#[tokio::test]
async fn a_modpacks_mods_come_from_its_site() {
    let fake = FakeDrive::start().await;
    let desktop = Computer::new("managed", "desktop");
    let version = |file_id| move |m: &mut InstanceMeta| m.origin = DownloadSource::CurseForge { project_id: 1, file_id };
    desktop.set_meta(version(1));
    for path in ["saves/a", "config/a", "mods/a.jar", "resourcepacks/a.zip"] {
        desktop.write(path, "1");
    }
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(**SyncState::load(&desktop.0).unwrap().folders.as_ref().unwrap(), [&DEFAULT_FOLDERS[..1], &DEFAULT_FOLDERS[2..3], &DEFAULT_FOLDERS[4..]].concat());
    assert_eq!(SyncState::load(&desktop.0).unwrap().pack(), PackState::Complete);

    let laptop = Computer::new("managed", "laptop");
    let cloud = CloudFolder::open(&fake.drive).await.unwrap();
    fs::remove_file(instance_meta_file(&laptop.0)).unwrap();
    download_new(&cloud, "1", &laptop).await.unwrap();
    assert_eq!(laptop.read("config/a").unwrap(), "1");
    assert!(!laptop.0.join("mods").exists());
    assert_eq!(SyncState::load(&laptop.0).unwrap().pack(), PackState::Missing);

    // A download of something else does not bring the pack.
    desktop.write("saves/a", "22");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(SyncState::load(&laptop.0).unwrap().pack(), PackState::Missing);
    SyncState::set_pack(&laptop.0, PackState::Complete).unwrap();
    assert_eq!(SyncState::load(&laptop.0).unwrap().pack(), PackState::Complete);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);

    desktop.set_meta(version(2));
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(SyncState::load(&laptop.0).unwrap().pack(), PackState::Missing, "upgraded elsewhere");

    assert!(SyncState::load(&laptop.0).unwrap().are_mods_missing());

    // With the mods synced after all, only the rest of the pack is missing.
    SyncState::save_settings(&desktop.0, None, Some(vec!["saves".into(), "mods".into()])).unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(laptop.read("mods/a.jar").unwrap(), "1");
    let state = SyncState::load(&laptop.0).unwrap();
    assert!(state.pack() == PackState::Missing && !state.are_mods_missing());
    let (synced, usual) = (state.synced_folders(), SyncState::usual_folders());
    assert_eq!(synced, ["saves", "mods"]);
    assert!(["config", "options.txt"].iter().all(|name| usual.iter().any(|k| k == name)), "{usual:?}");
    assert!(!usual.iter().any(|name| name == "resourcepacks" || name == "mods"), "{usual:?}");
    SyncState::set_pack(&laptop.0, PackState::Complete).unwrap();
    desktop.set_meta(version(3));
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
    let state = SyncState::load(&laptop.0).unwrap();
    assert!(state.pack() == PackState::Missing && !state.are_mods_missing(), "upgraded with its mods synced");
}

#[tokio::test]
async fn a_new_instance_gets_its_modpack_first_and_then_the_clouds_files_over_it() {
    let fake = FakeDrive::start().await;
    let desktop = Computer::new("pack-first", "desktop");
    let origin = DownloadSource::CurseForge { project_id: 1, file_id: 1 };
    desktop.set_meta(|m| m.origin = origin.clone());
    for path in ["saves/a", "config/a", "mods/a.jar", ".launcher/modlist.json"] {
        desktop.write(path, "desktop");
    }
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);

    let laptop = Computer::new("pack-first", "laptop");
    fs::remove_file(instance_meta_file(&laptop.0)).unwrap();
    let cloud = CloudFolder::open(&fake.drive).await.unwrap();
    let transfer = Transfer { cloud: &cloud, dir: &laptop.0, report: &|_| {} };
    let (manifest, meta) = transfer.find_new("1").await.unwrap();
    assert_eq!(meta.origin, origin);
    assert!(!instance_meta_file(&laptop.0).exists(), "nothing is here yet");

    for path in ["config/a", "config/b", "mods/a.jar", ".launcher/modlist.json"] {
        laptop.write(path, "pack");
    }
    // Two uploads during that install, after which the first revision is cleaned away.
    for text in ["newer", "newest"] {
        desktop.write("saves/a", text);
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    }
    let own = InstanceMeta { id: "1".into(), origin, ..Default::default() };
    assert!(transfer.download_new(&manifest, own.clone(), PackState::Incomplete).await.is_err());
    SwapFolders::of(&laptop.0).clear().unwrap();
    let (manifest, _) = transfer.find_new("1").await.unwrap();
    transfer.download_new(&manifest, own, PackState::Incomplete).await.unwrap();
    let read = ["saves/a", "config/a", "mods/a.jar", ".launcher/modlist.json"].map(|path| laptop.read(path).unwrap());
    assert_eq!(read, ["newest", "desktop", "pack", "pack"]);
    assert_eq!(laptop.read("config/b"), None, "a synced folder is as in the cloud");
    assert_eq!(SyncState::load(&laptop.0).unwrap().pack(), PackState::Incomplete);
    assert!(!laptop.0.join(LAUNCHER_DIR).join(BACKUP_DIR).exists());
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);
}

#[tokio::test]
async fn a_mod_turned_off_after_another_computer_left_out_the_mods_is_no_change() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("mods-left-out", &fake).await;
    desktop.write(".launcher/modlist.json", "[]");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
    SyncState::save_settings(&desktop.0, None, Some(vec!["saves".into()])).unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);

    laptop.write(".launcher/modlist.json", "[ ]");
    desktop.write("saves/World/level.dat", "day 2");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded, "not a conflict");
}

#[tokio::test]
async fn files_beside_the_folders_are_synced_without_choosing_them() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("files", &fake).await;
    desktop.write("servers.dat", "12345");
    desktop.write("options.txt", "123");
    let others = SyncState::settings(&desktop.0, false, &[]).unwrap().folders.pop().unwrap();
    assert_eq!(others, SyncFolder { name: OTHER_FILES.into(), chosen: true, link: false, size: Some(5) });
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(laptop.read("servers.dat").unwrap(), "12345");
    assert_eq!(laptop.read("options.txt").unwrap(), "123");
    let rows = SyncState::settings(&laptop.0, false, &[]).unwrap().folders;
    assert!(!rows.iter().any(|f| f.name == "servers.dat"), "it has no row of its own");

    if cfg!(windows) {
        fs::rename(laptop.0.join("servers.dat"), laptop.0.join("Servers.dat")).unwrap();
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate, "only in another case");
    }

    // Deleted on one computer, it goes from the other as well.
    fs::remove_file(laptop.0.join("servers.dat")).unwrap();
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(desktop.read("servers.dat"), None);
    assert_eq!(desktop.backup("servers.dat").unwrap(), "12345");

    // One that only the version not chosen has goes to the backup.
    laptop.write("notes.txt", "laptop");
    desktop.write("saves/World/level.dat", "day 2");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.take_cloud(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(laptop.read("notes.txt"), None);
    assert_eq!(laptop.backup("notes.txt").unwrap(), "laptop");
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);

    // Not chosen any more, they stay on every computer as they are.
    laptop.write("notes.txt", "mine");
    SyncState::save_settings(&desktop.0, None, Some(vec!["saves".into()])).unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.take_cloud(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(laptop.read("notes.txt").unwrap(), "mine");
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);

    // Nor do they mix in unasked once they are chosen again elsewhere.
    SyncState::save_settings(&desktop.0, None, Some(vec!["saves".into(), OTHER_FILES.into()])).unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert!(matches!(laptop.sync(&fake).await, SyncOutcome::Conflict(_)));
}

#[tokio::test]
async fn what_1_7_1_synced_goes_on() {
    let fake = FakeDrive::start().await;
    let desktop = Computer::new("old-list", "desktop");
    // In the order that 1.7.1 had.
    let old = || Some(["saves", "config", "mods", OTHER_FILES, "kubejs", "servers.dat"].map(String::from).to_vec());
    desktop.write("saves/a", "a");
    desktop.write("kubejs/a.js", "a");
    desktop.write("servers.dat", "a");
    // Only switched on, so the list was not the user's choice.
    let folders = Some(OLD_DEFAULT_FOLDERS.map(String::from).to_vec().try_into().unwrap());
    SyncState { folders, ..Default::default() }.save(&desktop.0).unwrap();
    assert_eq!(SyncState::load(&desktop.0).unwrap().folders, None);
    // The same without the screenshots is a choice.
    let folders = DEFAULT_FOLDERS.iter().filter(|f| **f != "screenshots").map(|f| f.to_string()).collect();
    SyncState::save_settings(&desktop.0, None, Some(folders)).unwrap();
    assert_eq!(SyncState::load(&desktop.0).unwrap().folders.unwrap().len(), 7);

    SyncState::save_settings(&desktop.0, None, old()).unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    let mut state = SyncState::load(&desktop.0).unwrap();
    state.folders = Some(old().unwrap().try_into().unwrap());
    let manifest = &mut state.synced.as_mut().unwrap().manifest;
    manifest.instance.folders = old().unwrap();
    fake.overwrite("manifest-1.json", &serde_json::to_vec(manifest).unwrap());
    state.save(&desktop.0).unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
    desktop.write("kubejs/b.js", "b");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(SyncState::load(&desktop.0).unwrap().folders.unwrap()[..], ["saves", "mods", "config", OTHER_FILES, "kubejs", "servers.dat"]);
}

/// It is no change that would be uploaded, or asked about on a second computer.
#[tokio::test]
async fn the_mod_records_that_1_7_1_compared_are_no_change() {
    let fake = FakeDrive::start().await;
    let desktop = Computer::new("old-records", "desktop");
    desktop.write("saves/a", "a");
    desktop.write(".launcher/modlist.json", "[1]");
    SyncState::save_settings(&desktop.0, None, Some(vec!["saves".into()])).unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    let as_1_7_1 = || {
        let mut state = SyncState::load(&desktop.0).unwrap();
        let records = fingerprints::of_records(&desktop.0, true).unwrap();
        state.synced.as_mut().unwrap().fingerprints.set(LAUNCHER_DIR, Some(records));
        state.save(&desktop.0).unwrap();
    };
    as_1_7_1();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
    desktop.write(".launcher/modlist.json", "[2]");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate, "not compared any more");

    as_1_7_1();
    desktop.set_meta(|meta| meta.description = "new".into());
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded, "a real change");
}

/// 2.1.1 wrote `"enabled":false` beside the choice.
#[tokio::test]
async fn a_sandbox_switched_off_in_2_1_1_is_no_change() {
    let fake = FakeDrive::start().await;
    let desktop = Computer::new("switched-off", "desktop");
    desktop.write("saves/a", "a");
    desktop.set_meta(|meta| meta.sandbox.switched_off = true);
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    let meta = InstanceMeta { jre_path: String::new(), ram_mb: 0, last_played: None, ..desktop.meta() };
    let json = serde_json::to_string(&meta).unwrap();
    let older = json.replace(r#"{"switchedOff":true"#, r#"{"enabled":false,"switchedOff":true"#);
    assert_ne!(older, json);
    let sha1 = |text: &str| crate::http_utils::sha1_hex(text.as_bytes());
    let mut state = SyncState::load(&desktop.0).unwrap();
    let records = Some(sha1(&format!("instance.json\n{}\n", sha1(&older))));
    state.synced.as_mut().unwrap().fingerprints.set(LAUNCHER_DIR, records);
    state.save(&desktop.0).unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
}

/// It would be uploaded, or asked about on a second computer.
#[tokio::test]
async fn a_sandbox_that_older_versions_wrote_as_off_is_no_change() {
    let fake = FakeDrive::start().await;
    let desktop = Computer::new("beta-records", "desktop");
    desktop.write("saves/a", "a");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    let as_older = |network: &str| {
        let sandbox = SandboxSettings::default();
        let meta = InstanceMeta { jre_path: String::new(), ram_mb: 0, last_played: None, sandbox, ..desktop.meta() };
        let json = serde_json::to_string(&meta).unwrap();
        let json = format!(r#"{},"sandbox":{{"enabled":false,"network":"{network}","domains":[]}}}}"#, json.strip_suffix('}').unwrap());
        let records = format!("instance.json\n{}\n", crate::http_utils::sha1_hex(json.as_bytes()));
        let mut state = SyncState::load(&desktop.0).unwrap();
        let records = Some(crate::http_utils::sha1_hex(records.as_bytes()));
        state.synced.as_mut().unwrap().fingerprints.set(LAUNCHER_DIR, records);
        state.save(&desktop.0).unwrap();
    };
    as_older("standard");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
    as_older("standard");
    desktop.set_meta(|meta| meta.description = "new".into());
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded, "a real change");
    desktop.set_meta(|meta| meta.sandbox.network = NetworkLevel::Strict);
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    as_older("strict");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
}

/// 1.7.5 knew no sandbox, and compares the same record as this version does.
#[test]
fn an_instance_without_a_sandbox_is_recorded_as_1_7_5_did() {
    let mut meta = InstanceMeta::default();
    assert!(serde_json::to_string(&meta).unwrap().ends_with(r#""lastPlayed":null}"#));
    meta.sandbox.enabled = true;
    assert!(serde_json::to_string(&meta).unwrap().contains(r#""sandbox":{"enabled":true"#));
    // 2.1.0 left out a choice that was not made.
    meta.sandbox = SandboxSettings { network: NetworkLevel::Strict, ..Default::default() };
    assert!(serde_json::to_string(&meta).unwrap().contains(r#""sandbox":{"network":"strict","domains":[]}"#));
}

#[tokio::test]
async fn the_mod_list_stays_with_mods_that_are_not_synced() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("mod-list", &fake).await;
    desktop.write(".launcher/modlist.json", "[1]");
    desktop.write(".launcher/pack_files.json", "[1]");
    laptop.write(".launcher/modlist.json", "[2]");
    SyncState::save_settings(&desktop.0, None, Some(vec!["saves".into()])).unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.take_cloud(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(laptop.read(".launcher/modlist.json").unwrap(), "[2]");
    assert_eq!(laptop.read(".launcher/pack_files.json"), None);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);
    // Which is then no change to sync either.
    desktop.write(".launcher/modlist.json", "[3]");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);

    // Synced again, the mods bring their list along.
    SyncState::save_settings(&desktop.0, None, Some(vec!["saves".into(), "mods".into()])).unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.take_cloud(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(laptop.read(".launcher/modlist.json").unwrap(), "[3]");
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);
}

/// A link needs no rights as a junction on Windows.
fn link(to: &Path, at: &Path) {
    #[cfg(windows)]
    {
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(at).arg(to).output().unwrap();
        assert!(made.status.success(), "{made:?}");
    }
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(to, at).unwrap();
}

#[tokio::test]
async fn a_linked_folder_is_left_out_of_the_sync() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("link", &fake).await;
    let shared = Computer::new("link", "shared");
    shared.write("a.jar", "shared");
    fs::remove_dir_all(laptop.0.join("mods")).unwrap();
    link(&shared.0, &laptop.0.join("mods"));
    laptop.write("saves/World/level.dat", "day 2");
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(desktop.read("saves/World/level.dat").unwrap(), "day 2");
    assert_eq!(desktop.read("mods/a.jar").unwrap(), "a", "not taken for deleted");
    assert!(SyncState::settings(&laptop.0, false, &[]).unwrap().folders.iter().any(|f| f.link && !f.chosen && f.name == "mods"));

    // Chosen again on the other computer, they do not replace the link.
    desktop.write("mods/a.jar", "newer");
    desktop.write("saves/World/level.dat", "day 3");
    SyncState::save_settings(&desktop.0, None, Some(vec!["saves".into(), "mods".into()])).unwrap();
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
    assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "day 3");
    assert_eq!(laptop.read("mods/a.jar").unwrap(), "shared");
    assert_eq!(shared.read("a.jar").unwrap(), "shared");
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);
}

#[tokio::test]
async fn an_instance_is_downloaded_to_a_computer_without_it() {
    let fake = FakeDrive::start().await;
    let (desktop, _laptop) = in_step("download-new", &fake).await;
    desktop.set_meta(|m| (m.ram_mb, m.jre_path) = (16384, "C:/desktop/java.exe".into()));
    desktop.write("config/a.toml", "a");
    assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
    let cloud = CloudFolder::open(&fake.drive).await.unwrap();
    let listed = cloud.repair().await.unwrap().instances.remove(0);
    let state = |computer: &Computer| SyncState::load(&computer.0).unwrap();

    let tablet = Computer::new("download-new", "tablet");
    // Only what a new instance's folder holds.
    fs::remove_file(instance_meta_file(&tablet.0)).unwrap();
    tablet.write(".launcher/installing", "");
    download_new(&cloud, "1", &tablet).await.unwrap();
    assert_eq!(tablet.read("saves/World/level.dat").unwrap(), "day 1");
    assert_eq!(tablet.read("config/a.toml").unwrap(), "a");
    let meta = tablet.meta();
    assert_eq!((meta.name.as_str(), meta.ram_mb, meta.jre_path.as_str()), ("Pack", 2048, ""));
    assert_eq!(tablet.sync(&fake).await, SyncOutcome::UpToDate);
    assert!(!tablet.0.join(".launcher/sync-backup").exists());

    assert_eq!(state(&tablet).is_behind(cloud.id(), &listed), false);
    assert_eq!(state(&tablet).is_behind(cloud.id(), &CloudInstance { revision: 9, ..listed }), true);
    assert!(state(&tablet).is_enabled(false));
    assert!(!state(&desktop).is_enabled(false), "not switched on");
    assert!(matches!(download_new(&cloud, "2", &tablet).await, Err(Error::Cloud(_))));
}

#[test]
fn a_swap_out_of_the_instance_is_refused() {
    for bad in ["../evil", "C:/evil", "/evil", "", ".launcher", ".launcher/sync.json", ".launcher/icon.a/../../evil", "saves/x"] {
        let computer = Computer::new("bad-swap", "desktop");
        computer.write("saves/level.dat", "old");
        let ready = format!("{LAUNCHER_DIR}/{READY_DIR}");
        let swap = Swap { replaced: vec![], removed: vec!["saves".into(), bad.into()] };
        write_json(computer.0.join(&ready).join(SWAP_FILE), &swap).unwrap();
        assert!(matches!(finish_swap(&computer.0), Err(Error::Invalid(_))), "{bad}");
        assert_eq!(computer.read("saves/level.dat").unwrap(), "old", "{bad}");
    }
}

#[tokio::test]
async fn a_copy_of_another_instance_is_refused() {
    let fake = FakeDrive::start().await;
    let (desktop, laptop) = in_step("other-id", &fake).await;
    let mut manifest = SyncState::load(&desktop.0).unwrap().synced.unwrap().manifest;
    (manifest.instance.id, manifest.instance.revision) = ("2".into(), 2);
    let cloud = CloudFolder::open(&fake.drive).await.unwrap();
    let manifest = serde_json::to_vec(&manifest).unwrap();
    fake.add(&cloud.instance_folder("1").await.unwrap(), "manifest-2.json", &manifest);
    assert!(matches!(laptop.try_sync(&fake, None).await, Err(Error::Invalid(_))));

    let tablet = Computer::new("other-id", "tablet");
    assert!(matches!(download_new(&cloud, "1", &tablet).await, Err(Error::Invalid(_))));
    // The manifest is right here, but the settings in its archive are of "1".
    fake.add(&cloud.instance_folder("2").await.unwrap(), "manifest-2.json", &manifest);
    assert!(matches!(download_new(&cloud, "2", &tablet).await, Err(Error::Invalid(_))));
}

#[test]
fn an_older_revision_in_the_cloud_is_not_taken_unasked() {
    let manifest = |revision| {
        Manifest::new(
            CloudInstance {
                id: "1".into(),
                name: "Pack".into(),
                game_version: "1.20.1".into(),
                mod_loader: InstanceMeta::default().mod_loader,
                folders: Vec::new(),
                revision,
                synced_at: 1,
                synced_by: "DESKTOP".into(),
            },
            Vec::new(),
        )
    };
    let (six, seven) = ([manifest(6)], manifest(7));
    assert_eq!(Step::choose(Some(&seven), false, &six, None), Step::Ask);
    assert_eq!(Step::choose(Some(&six[0]), false, std::slice::from_ref(&seven), None), Step::Download(&seven));
    // The chosen one is not the newest any more.
    let chosen = SyncChoice::Cloud(six[0].instance.clone());
    assert_eq!(Step::choose(None, true, std::slice::from_ref(&seven), Some(&chosen)), Step::Ask);
}

#[test]
fn bad_folders_are_refused() {
    for bad in [&["../saves"][..], &["C:"], &[".Launcher"], &[""], &["saves", "Saves"], &["a/b"]] {
        let folders: Vec<String> = bad.iter().map(|f| f.to_string()).collect();
        assert!(Folders::try_from(folders).is_err(), "{bad:?}");
    }
    assert!(Folders::try_from(DEFAULT_FOLDERS.map(String::from).to_vec()).is_ok());
    let computer = Computer::new("bad-folders", "desktop");
    let bad = serde_json::to_string(&SyncState::default()).unwrap().replace("\"folders\":null", "\"folders\":[\"../..\"]");
    assert!(bad.contains("../.."));
    computer.write(&SyncState::path(), &bad);
    assert_eq!(SyncState::load(&computer.0).unwrap().folders, None);
}

/// An empty folder for a storage, removed when dropped.
fn place(test: &str) -> Computer {
    let place = Computer::new(test, "storage");
    fs::remove_dir_all(&place.0).unwrap();
    fs::create_dir(&place.0).unwrap();
    place
}

/// What every storage has to do, with one computer after the other.
async fn syncs(test: &str, storage: Storage, place: &Computer) {
    let (desktop, laptop) = in_step(test, &storage).await;
    desktop.write("saves/World/level.dat", &"day 2 ".repeat(200_000));
    desktop.write("note #1 100%.txt", "a name that an address has to quote");
    for day in ["day 3", "day 4", "day 5"] {
        desktop.write("saves/World/region.mca", day);
        assert_eq!(desktop.sync(&storage).await, SyncOutcome::Uploaded);
    }
    assert_eq!(laptop.sync(&storage).await, SyncOutcome::Downloaded);
    assert_eq!(laptop.read("saves/World/region.mca").unwrap(), "day 5");
    assert_eq!(laptop.read("note #1 100%.txt"), desktop.read("note #1 100%.txt"));
    assert_eq!(desktop.sync(&storage).await, SyncOutcome::UpToDate);

    desktop.write("saves/World/region.mca", "desktop");
    laptop.write("saves/World/region.mca", "laptop");
    assert_eq!(desktop.sync(&storage).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.keep_here(&storage, false).await, SyncOutcome::Uploaded);
    assert_eq!(desktop.sync(&storage).await, SyncOutcome::Downloaded);
    assert_eq!(desktop.read("saves/World/region.mca").unwrap(), "laptop");

    let cloud = CloudFolder::open(&storage).await.unwrap();
    cloud.set_running("1", "LAPTOP", true).await.unwrap();
    assert_eq!(cloud.running("1").await.unwrap()[0].computer, "LAPTOP");
    cloud.set_running("1", "LAPTOP", false).await.unwrap();
    assert!(cloud.running("1").await.unwrap().is_empty());
    assert_eq!(cloud.repair().await.unwrap().instances.len(), 1);
    // Another computer that locks it, whatever its clock says.
    let refused = cloud.locked("1", "DESKTOP", async { cloud.locked("1", "LAPTOP", async { Ok(()) }).await }).await;
    assert!(matches!(refused, Err(Error::Busy(_))), "{refused:?}");

    // Only the last two revisions are left, and nothing of the uploads, also of broken ones.
    let own = place.0.join(OWN_FOLDER);
    let folder = own.join(cloud.instance_folder("1").await.unwrap());
    fs::write(folder.join("part-LAPTOP-saves-2.tar.gz"), "cut off").unwrap();
    fs::create_dir(folder.parent().unwrap().join("deleting-1798091788713-0f3a9c21~folder")).unwrap();
    fs::write(folder.parent().unwrap().join("deleting-1798091788713-0f3a9c21~folder/saves"), "old").unwrap();
    desktop.write("saves/World/region.mca", "day 6");
    assert_eq!(desktop.sync(&storage).await, SyncOutcome::Uploaded);
    assert_eq!(laptop.sync(&storage).await, SyncOutcome::Downloaded);
    let mut names = Vec::new();
    let mut folders = vec![own];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap().flatten() {
            if entry.path().is_dir() {
                folders.push(entry.path());
            }
            names.push(entry.file_name().into_string().unwrap());
        }
    }
    assert!(names.iter().all(|name| name.contains('~')), "{names:?}");
    assert_eq!(names.iter().filter(|name| name.contains("~manifest-")).count(), 2, "{names:?}");
    assert_eq!(names.iter().filter(|name| name.contains("~saves-")).count(), 2, "{names:?}");

    cloud.delete_instance("1", "DESKTOP").await.unwrap();
    assert_eq!(laptop.sync(&storage).await, SyncOutcome::Removed);
}

#[tokio::test]
async fn a_folder_syncs() {
    let place = place("folder");
    syncs("folder", Storage::Folder(LocalFolder::new(&place.0)), &place).await;
}

#[cfg(windows)]
#[tokio::test]
async fn a_left_over_that_cannot_be_removed_is_in_nobodys_way() {
    use std::os::windows::fs::OpenOptionsExt;
    let place = place("left");
    let storage = Storage::Folder(LocalFolder::new(&place.0));
    let (desktop, _laptop) = in_step("left", &storage).await;
    let cloud = CloudFolder::open(&storage).await.unwrap();
    let folder = place.0.join(OWN_FOLDER).join(cloud.instance_folder("1").await.unwrap());
    let instances = folder.parent().unwrap();
    let left = |id: &str| {
        let left = instances.join(format!("deleting-1798091788713-0f3a9c21~{id}"));
        fs::create_dir(&left).unwrap();
        fs::write(left.join("saves"), "old").unwrap();
        fs::OpenOptions::new().read(true).share_mode(0).open(left.join("saves")).unwrap()
    };
    let _of_another = left("2");
    fs::write(folder.join("part-LAPTOP-saves-2.tar.gz"), "cut off").unwrap();
    desktop.write("saves/World/region.mca", "day 2");
    assert_eq!(desktop.sync(&storage).await, SyncOutcome::Uploaded);
    assert!(!folder.join("part-LAPTOP-saves-2.tar.gz").exists());

    // Only what is left of the same instance makes its deletion fail, until it is gone.
    let of_this = left("1");
    cloud.delete_instance("1", "DESKTOP").await.unwrap_err();
    cloud.delete_instance("1", "DESKTOP").await.unwrap_err();
    drop(of_this);
    cloud.delete_instance("1", "DESKTOP").await.unwrap();

    // Up to 2.3.1 the name did not tell of which instance it is.
    let of_any = left("folder");
    cloud.delete_instance("1", "DESKTOP").await.unwrap();
    drop(of_any);
    cloud.delete_instance("1", "DESKTOP").await.unwrap();
    assert!(!instances.join("deleting-1798091788713-0f3a9c21~folder").exists());
}

#[tokio::test]
async fn a_webdav_server_syncs() {
    let place = place("webdav");
    let storage = Storage::WebDav(serve_webdav(place.0.clone()).await);
    syncs("webdav", storage, &place).await;
}

#[tokio::test]
async fn another_storage_gets_a_copy_of_its_own() {
    let (first, second) = (place("first"), place("second"));
    let [first, second] = [&first, &second].map(|place| Storage::Folder(LocalFolder::new(&place.0)));
    let (desktop, laptop) = in_step("switch", &first).await;
    assert_eq!(desktop.sync(&second).await, SyncOutcome::Uploaded);
    // It has the same files, but that is only known once it has the same revision.
    assert!(matches!(laptop.sync(&second).await, SyncOutcome::Conflict(_)));
    assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "day 1");
}

#[test]
fn a_folder_in_the_instance_root_is_known() {
    let is_in = |picked: &str, root: &str| LocalFolder::new(&PathBuf::from(picked)).is_in(root);
    assert!(is_in("/games", "/Games"));
    assert!(is_in("/games/cloud", "/games"));
    // The launcher's own folder is the root.
    assert!(is_in("/", "/Yaminabe Launcher"));
    assert!(!is_in("/", "/games"));
    assert!(!is_in("/games 2", "/games"));
}

#[tokio::test]
async fn a_drive_that_is_not_there_is_not_made() {
    let place = place("gone");
    let storage = Storage::Folder(LocalFolder::new(&place.0.join("NAS")));
    let error = CloudFolder::open(&storage).await.err().unwrap().to_string();
    assert!(error.contains("cannot be reached"), "{error}");
    assert!(!place.0.join("NAS").exists());
}
