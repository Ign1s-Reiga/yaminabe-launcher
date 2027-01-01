# Cloud Sync: plan for 1.7.0

Sign in to Google Drive in the launcher, and keep chosen instances in sync between
computers through a folder that belongs to the launcher. Part of issue #252.

Status: all steps are built, and signing in and syncing work with the real Google Drive.
Google Drive comes first. OneDrive has been
tried and works, see the end, and can follow later.

## What the user sees

- **Settings → Cloud Sync:** a list of the storages that are set up, to select the one in
  use. A button opens a dialog that sets one up: Google Drive with a sign-in, a folder or
  NAS, or a WebDAV server. And a switch to sync all instances, also new ones.
- **Instance page:** a "Sync now" button left of the play button, while the instance
  is synced. If both sides have changed, a dialog asks which one to keep.
- **Instance → Settings:** a sync switch, a checkbox with its size for each
  folder, and when it was last synced. All folders that are not among the usual ones
  are in the group "Other folders and files", and both groups have a box for all.
- **Library → Cloud:** instances that are only in the cloud, each with a "Sync"
  button that brings it to this computer and keeps it synced, and a "Delete" button.
- **Deleting a cloud copy:** there, or in the settings of an instance that this computer
  has. A dialog asks first.
- **Library:** a small sync state on each card.
- **Activity dock:** upload and download progress, like an install, and how a sync
  ended.

## The cloud folder

The launcher keeps its files in `appDataFolder`, a hidden folder that Google has for
each app. The user does not see them between their own files. The launcher asks for
the permission `drive.appdata`, which covers only that folder. Google rates it
"non-sensitive".

```
appDataFolder/
├── registry.json
└── instances/<instance id>/
    ├── manifest-7.json
    ├── running-DESKTOP.json
    ├── uploading-DESKTOP.json
    ├── launcher-7.tar.gz
    ├── saves-7.tar.gz
    ├── config-5.tar.gz
    └── mods-3.tar.gz
```

- One archive per chosen folder, so only changed folders are uploaded.
- The number is the revision that uploaded it. An upload never overwrites an
  archive, so one that stops halfway damages nothing.
- `launcher` holds the instance's settings and mod list, and is always included.
  It leaves out what belongs to one computer: the "running here" and install
  markers, the sync state, and caches.
- `manifest-7.json` is uploaded last. It says which archives make up revision 7,
  with their sizes, SHA-1 and Google file IDs. Without it, the revision does not
  count. Two computers uploading at once make two archives of one name, which only
  the ID tells apart.

Up to 1.7.4 it was a normal folder, `Yaminabe Launcher`. Google cannot move files from
there into the hidden one, so after the new sign-in each instance is uploaded again.
A revision of the old folder, or of another account, does not count any more. A computer
that has one asks once which version to keep. The old folder stays until the user
deletes it.

In return the user cannot take a world out in the browser, only with a launcher. If
they remove the app from their Google Drive, or delete its hidden data in the settings
there, the cloud's copies are gone. Those on the computers stay.

### A folder, a NAS or WebDAV

Since 2.3.0 the same files can also be kept in a folder of the user's choice, on a drive
or a network share, or on a WebDAV server. The launcher makes the folder
`Yaminabe Launcher` in it. What is said here about Google Drive holds for all of them,
with these differences:

- Google gives each file an ID, and two files can have the same name. Elsewhere every name
  begins with the time and a random part, as in
  `1798091788713-0f3a9c21~saves-7.tar.gz`, and the path is the ID. IDs come from files of
  other computers, so one that leads out of the folder is refused.
- An upload goes to a `part-…` file and is renamed once it is whole. Nobody finds half of it.
- The names follow the clocks of the computers, not that of one server. So of two that
  lock an instance at once, both give way, and not only the later one.
- Windows can show an outdated list of a network share for some seconds. If two computers
  so upload at once, the next sync asks which version to keep.
- A chosen folder that is not there, as its drive is not connected, is not made.
- WebDAV has no uploads in parts, so one that breaks off starts over. The server's limits
  for the size of a file and the time of an upload have to allow the largest archive.
- The WebDAV password is only in the system's credential store. `http://` is allowed, as many
  NAS in a home network offer no more, but the settings warn that all is sent unencrypted.
- A folder that another app syncs, such as OneDrive, works too. That app has to be done
  before another computer syncs, or that one sees old or missing files.

All instances use one storage. Another one starts empty: each instance is uploaded there
again, and if another computer was first, the launcher asks once which version to keep. The
old copies stay. Several storages can be set up. The first one is used at once, and after
that only the user switches.

### registry.json

Every launcher reads this first, to know which instances can be synced:

```json
{
  "format": 1,
  "instances": [
    {
      "id": "1798091788713",
      "name": "My Pack",
      "gameVersion": "1.20.1",
      "modLoader": "forge",
      "folders": ["saves", "config", "mods"],
      "revision": 7,
      "syncedAt": 1798091788713,
      "syncedBy": "DESKTOP"
    }
  ],
  "uploads": [
    { "instance": "1798091788713", "computer": "LAPTOP", "seen": 1798091788713 }
  ]
}
```

`uploads` says which computers have begun to upload an instance and are not done, also
because it broke off. Another computer warns of that before it launches the instance,
for up to a day. It is only a notice: if two computers save the registry at once it can
get lost, and then the lock and the "running" file below still count.

Google documents no way to save a file only if nobody changed it meanwhile. Two
computers saving the registry at once could so drop each other's entry. That
must not lose data:

- The manifests are what counts, and they are never overwritten. The registry is
  only the list of them.
- After saving the registry, a launcher reads it again, and redoes its entry if
  that is gone.
- An entry that is still missing is made again from the manifests, and so is a
  damaged registry.
- While a computer uploads an instance, its `uploading-<computer>.json` locks it:
  another computer that wants to upload gets told to try again later. Of two that
  lock at once, the later one gives way. The lock is renewed every 2 minutes and
  stops counting after 15, as when that computer crashed. It is a file of its own
  and not a field here, where two computers could overwrite each other's.
- A revision is published only if the cloud has none as new, and the launcher
  looks again right after. If another computer was faster, it asks which one to
  keep. Both are complete.

The earlier revision's archives are kept as a backup, and older ones deleted. A
launcher that does not know the `format` stops, and asks for an update. A manifest has
format 2 since 1.7.3, as 1.7.1 would launch a modpack without the mods that are left out.
It still reads those of format 1. An instance is so locked for older launchers from its
first upload by a newer one.

## Which folders

| At first | Folders |
|---|---|
| On | `saves`, `mods`, `config`, `resourcepacks`, `shaderpacks`, `screenshots`, `options.txt`, and the other files directly in the instance's folder as one choice |
| Off | every other folder, such as a modpack's `kubejs` |
| Never | `logs`, `crash-reports`, `*.log`, caches, links |

In the list of folders the other files stand as `*`, and also by name, as each has its
own archive. A file that is new since the last sync is so included by itself.

An instance installed from a modpack also leaves out `mods` and `resourcepacks` at
first. Each computer gets them from CurseForge or Modrinth instead:

- **New on this computer:** the launcher first installs the modpack, and then puts what
  the cloud holds over it. If the cloud's part fails, nothing stays, and it can be tried
  again. If only the modpack fails, the next launch tries that again.
- **Another version of the pack later:** after the download, the launcher installs that
  version over the instance, as an upgrade does. What is synced stays as it arrived.
  In the usual folders that are not synced, such as `config`, the files that are there
  stay, and only new ones are added. `mods` and `resourcepacks` are as in the pack. At the next launch or sync only the mods that could not be
  downloaded are tried again, and the sync counts as done also if that fails.

An instance without a modpack is only downloaded. Until another version is installed,
the instance does not launch, as worlds lose the items of missing mods. If the mods are
synced and only the rest is missing, the launcher asks. Mods that the user added by hand are not carried over then.

Settings → Cloud Sync has the same list for all instances. A tick there counts
until the user chooses an instance's folders, or it was synced. What is left out stays
as it is on each computer.

A folder that is a link (a shortcut that acts as a folder, such as a junction) leads to
files that are not the instance's. The first sync of a computer that has one takes the
folder out of the instance's list, for every computer. It is not taken for deleted: the
others keep theirs. A link deeper inside a folder stops the upload with a message.

Up to 1.7.1 `*` also stood for all other folders. An instance synced then keeps the
folders named in its list, and folders new since are left out.

Without `mods`, each computer keeps its own mod list and record of the modpack's files.
They then also are no change to sync.

The choice is stored in the registry, so it is the same on every computer.

## When it syncs

`.launcher/sync.json` remembers the revision this computer last had, and a
fingerprint (paths, sizes and times) of each folder. For the launcher's own few
files the content counts instead. The Java path and memory stay as each computer
has them. When it was last played is no change by itself, and the later time is kept.

| Changed here | Newer in the cloud | What happens |
|---|---|---|
| No | No | Nothing |
| Yes | No | Upload |
| No | Yes | Download |
| Yes | Yes | Ask which one to keep, and back up the other |

- **Before a launch:** check, and download if the cloud is newer. Changes made only
  here wait until the game ends, so that an upload does not hold it up.
- **After the game ends:** upload what changed.
- **"Sync now":** the same check by hand, but not while the game runs, also if the
  launcher was restarted meanwhile. Then it also does not launch a second copy. If it
  cannot be told whether the game runs, nothing is synced, but the game can be launched.
- **Offline:** the game launches anyway, after waiting at most 10 seconds for each
  answer, and at most 30 for a sync after the last game that finds no connection (without a launch
  that waits, that sync goes on trying for about 3 minutes), with a notice in its log. If both sides changed meanwhile, the next sync
  asks.
- **Running on another computer:** each computer puts a `running-<computer>.json`
  into the instance's cloud folder at a launch, and deletes it once the changes are
  uploaded, or once the game ends with the sync switched off, or at a sign-out.
  Others then warn as for the marker file in a synced folder, for up to a day. It is not in the registry, where two computers could overwrite each other's.

A sync takes the instance's activity slot, like an upgrade. It cannot be
launched, changed or deleted meanwhile, and closing the window minimizes it.

## Keeping worlds safe

- A download is checked against its size and SHA-1, and unpacked to a temporary
  folder on the same drive. Only once every folder has arrived are they swapped with
  the old ones.
- If the swap fails, as while a program has a file open, the old folders are put
  back and the download is dropped. The next sync downloads it again.
- A swap that a crash cut short is finished at the next start, launch or sync.
- An upload cut short after its manifest arrived is recognized as this computer's
  own at the next sync, so it is no conflict, also if another computer has uploaded
  the next one since.
- An answer to the conflict question counts only for the versions it showed. If
  another computer has uploaded since, the question comes again.
- After uploads at once, the chosen revision is published again as the only newest
  one, so that nobody else has to choose. If that fails, the download still counts,
  and the next sync asks again.
- A folder the other computer added to the sync never replaces one that exists
  here without asking. If it added the other files, the launcher also asks about those
  that only this computer has.
- With the other files synced, those that the chosen version does not have are set aside
  too. Otherwise the next sync would bring them to every computer.
- The replaced folders are kept as one backup per instance, in
  `.launcher/sync-backup/`, until the next download.
- Archives with absolute paths, `..` or links are refused.
- Deleting a cloud copy removes all its revisions for good, but nothing on any computer.
  It leaves `deleted.json` in the instance's folder. A computer that had synced it switches
  its sync off when it finds that instead of a revision, and does not upload it again.
  A launcher older than 2.2.0 does not know the file and does upload it again.
- Nothing is deleted in the cloud without asking. Deleting an instance here
  leaves its cloud copy, and it can be downloaded again.
- A full Google Drive stops the upload with a clear message, and the earlier
  revision stays.

## Sign-in

- The launcher has one Google OAuth client for all users, built in from
  `YAMINABE_GOOGLE_CLIENT_ID` and `YAMINABE_GOOGLE_CLIENT_SECRET`. Users only sign
  in. [google-drive-setup.md](google-drive-setup.md) says how the maintainer sets
  it up. There is still no server.
- The ID is plain text, as every sign-in shows it. The secret is masked in the app, so
  a search for text does not find it. Someone determined can still read it out. Google
  does not count it as confidential for desktop apps, and it opens
  nobody's Drive without their sign-in.
- All users share the project's quota, one million units a minute. A request that
  is refused for it is repeated after a pause.
- The launcher opens the normal browser at Google's sign-in page, and Google sends
  the answer back to the launcher on this computer (`http://127.0.0.1:<port>`,
  with PKCE). Google does not allow a sign-in page inside the app.
- The browser waits until the launcher has traded that answer for a sign-in, so its
  last page says whether it really worked.
- The refresh token is kept in the system's credential store.
- Signing out deletes it on this computer only. Revoking the token at Google would
  sign the user out on all their computers.

## Steps

One branch and pull request each.

0. **Try Google Drive's rules** with a small test program and a real account.
1. **Archives:** pack and unpack a folder as `.tar.gz`, with the safety checks.
2. **Google Drive client:** read, upload in parts, delete. The sign-in is built.
3. **Registry and manifests:** read, save, check, and repair the registry.
4. **Sync:** the table above, `sync.json`, swap and backup.
5. **Settings pages:** switches, folder choice, "Sync now".
6. **Library:** cloud-only instances, download, sync state, the conflict question.
7. **Automatic sync** before a launch and after the game.

Tests: steps 1, 3 and 4 against temporary folders and a fake cloud, including an
upload that stops halfway, two computers saving at once, and every row of the
table. Before the release, by hand: two computers and one real world.

## To find out in step 0

1. Does a second sign-in, as from another computer, see the files of the first?
   And one with another OAuth client of the same project?
2. Does an upload in parts continue after a break, with the same bytes at the end?
3. How soon does another sign-in see a new manifest and registry?
4. Is any other file of the user visible? None should be.

## Not in 1.7.0

- OneDrive and Dropbox, other than as a folder that their own app syncs.
- Merging two changed worlds. One of them is kept, the other is a backup.
- Uploading only the changed parts of a world. A changed world uploads its whole
  `saves` archive again.

## Good to know

An Instance Root inside a folder that a sync app syncs keeps working. Using both
for the same instance would sync it twice, so the launcher warns about it.

## What the OneDrive test showed, for later

Tried on 2026-12-24 with a real personal account, asking only for
`Files.ReadWrite.AppFolder`.

- Sign-in, uploads in parts and downloads work, and Azure needed no change.
- The folder is `Apps/Yaminabe Launcher`.
- An outdated save is refused with 412, also by the simple upload. Of two uploads
  in parts at once, the second fails with 404.
- OneDrive gives only a `quickXorHash`.
- Not known yet: whether the user's other files are visible. Listing the top level
  answered 200 instead of a refusal.

## Sources

Google Drive:

- [Publishing status](https://support.google.com/cloud/answer/15549945)
- [Limits](https://developers.google.com/workspace/drive/api/guides/limits)
- [Permissions](https://developers.google.com/workspace/drive/api/guides/api-specific-auth)
- [Sign-in for desktop apps](https://developers.google.com/identity/protocols/oauth2/native-app)
- [When a sign-in ends](https://developers.google.com/identity/protocols/oauth2)
- [Uploads](https://developers.google.com/workspace/drive/api/guides/manage-uploads)
- [File fields](https://developers.google.com/workspace/drive/api/reference/rest/v3/files)
- [Verification](https://support.google.com/cloud/answer/13463073)

OneDrive:

- [App folder](https://learn.microsoft.com/en-us/graph/onedrive-sharepoint-appfolder)
- [Upload in parts](https://learn.microsoft.com/en-us/graph/api/driveitem-createuploadsession?view=graph-rest-1.0)
- [Simple upload, up to 250 MB](https://learn.microsoft.com/en-us/graph/api/driveitem-put-content?view=graph-rest-1.0)
- [Device code sign-in](https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-device-code)
