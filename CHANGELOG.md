# Changelog

Notable changes to Yaminabe Launcher. The launcher reads this file directly, so
each release is a `## <version> — <date>` heading followed by bullet points.

## 2.4.2 — 2027-01-02

- The icon pinned to the taskbar no longer turns white after an update. If yours is white,
  unpin it and pin it again once, after updating to this version.
- If the launcher has not started after 30 seconds, it asks whether to quit or to wait.
- Pressing a bookmark button twice quickly undoes the first press, and "No bookmarks yet" no
  longer shows for a moment while your bookmarks load.
- A modpack's icon is saved right into the instance that was just installed.

## 2.4.1 — 2027-01-02

- JVM arguments are colored by kind, in the settings and in those of an instance: memory,
  `-XX:` options, `-D` properties and others. The field grows with its text.
- Buttons in the About section have icons: check for updates, the privacy policy, the source
  code and reporting a problem.

## 2.4.0 — 2027-01-02

- An instance's page shows how long it was played in all, counted from this version on. With
  Cloud Sync that is the time on all your computers together.
- New: Statistics. Switch it on in the settings to record each time you play. Its page shows
  your play time by day, month and instance. The records stay on your computer.
- The settings have an About section: updates, the privacy policy, the version, the license,
  the source code, and where to report a problem.
- The page that opens a yaminabe room says which name Windows shows when it asks about the
  network.
- Fixed: after an update from 2.3.2 or older, Google Drive could count as set up without a
  sign-in if saved passwords could not be read.
- Fixed: trying the deletion of an instance's copy again could fail because of files that
  2.3.1 or older had left of another instance.

## 2.3.3 — 2027-01-02

- Fixed: for up to 10 seconds after the storage was switched, a game could fail to start. It
  now waits for the switch.
- Fixed: after an update from 2.3.1 or older, syncs could be skipped without an error if the
  sign-in to Google Drive could not be read.
- Fixed: if the deletion of an instance's copy had failed in 2.3.1 or older, trying it again
  could succeed although files were left.

## 2.3.2 — 2027-01-01

- Fixed: if the storage was switched right before a game started, or a switch was refused,
  other computers could miss a warning about this one.
- Fixed: a file in the storage that could not be removed stopped the clean-up of all others,
  and made the deletion of any instance's copy fail.
- Fixed: Google Drive counted as set up without a sign-in if saved passwords could not be
  read.
- Fixed: on Linux and macOS, a game that saved for over 30 seconds after Stop was shown as
  crashed.

## 2.3.1 — 2027-01-01

- Fixed: an upload to a folder that was full could count as complete, with a cut-off file.
- Fixed: uploads that broke off and deletions that failed left hidden files in a sync
  folder or on a WebDAV server. The next sync removes them.
- Fixed: the storage could be switched while a synced instance was running, so other
  computers were no longer warned about it.
- Fixed: if a saved password could not be read, Cloud Sync's settings showed only an error.
- Fixed: the folder that holds the Instance Root could be chosen as the sync folder, even
  if both then used the same folder.
- Fixed: a new yaminabe was shown under Default while it was being installed.
- Fixed: on Linux and macOS, a crash long after pressing Stop was not shown as a crash.

## 2.3.0 — 2027-01-01

- New: Cloud Sync also works with a folder, such as one on a NAS, and with a WebDAV
  server such as Nextcloud. Set up a storage in Settings → Cloud Sync. You can set up
  several and choose which one is used.
- New: the launcher comes with JVM arguments that help against stutter. If you left the
  field empty, they are filled in. Arguments that you entered stay.
- The Library shows every instance that is being installed, also from a modpack.
- Fixed: in a yaminabe for Quilt, a mod that needs Quilted Fabric API could get Fabric
  API instead.
- Fixed: a game that took long to end after Stop could still count as crashed, which
  showed all hidden mods.

## 2.2.4 — 2027-01-01

- Fixed: a yaminabe for Quilt could hardly be drawn while Modrinth was down.
- Fixed: if a yaminabe cannot be drawn and a site is down, the message now names the site.
- Fixed: a game that took a while to end after Stop could count as crashed, which showed
  all hidden mods.

## 2.2.3 — 2027-01-01

- Fixed: a copy that you deleted from Google Drive could come back from another computer
  if the connection broke during the deletion, or if that computer's clock was ahead.
- Fixed: a yaminabe could not be drawn while CurseForge was down. It now uses Modrinth
  alone then.
- Fixed: if the game could not be stopped and crashed later, that did not count as a
  crash.

## 2.2.2 — 2027-01-01

- Fixed: in 2.2.1, a copy that you deleted from Google Drive could come back from a
  computer whose sync you had switched on but not used yet. Update all your computers.
- Fixed: in 2.2.1, a deletion that broke off could leave files in Google Drive. A copy
  is now deleted in one step.
- Fixed: stopping the game could still show all hidden mods if Windows reported an error.
- Fixed: a short problem at CurseForge made a yaminabe use only Modrinth, and blamed a
  player's API key.
- Fixed: leaving the Yaminabe page while a room opened could lead to a second room.

## 2.2.1 — 2027-01-01

- Fixed: a yaminabe that failed to install was lost for that player. The room now has a
  "Try Again" button.
- Fixed: a yaminabe could have a name that Windows does not allow, and then failed for
  everyone after the mods were drawn.
- Fixed: a yaminabe could start with older settings than the ones on the screen.
- Fixed: stopping the game with Stop showed all hidden mods.
- Fixed: one player's wrong or expired CurseForge API key made a yaminabe fail. The mods
  then come only from Modrinth.
- Fixed: a yaminabe for Quilt left out all mods that need Fabric API.
- Fixed: Cloud Sync switched itself off again when you turned it on after the copy in
  Google Drive was deleted on another computer.
- Fixed: a copy in Google Drive could come back if the connection broke while you
  deleted it. Delete it again to finish.

## 2.2.0 — 2026-12-31

- New: **Yaminabe**. Two or more players each throw random mods into one pot, and all
  get the same modpack. Choose it at "Create New Instance". One player opens a room and
  sends the invite code. The filters, such as minimum downloads and kinds of mods, count
  for everyone.
- Nobody knows what is in the pot: the Mods tab hides each mod until you click it.
- Players in the same network can join at once. Others need a VPN or a forwarded port.
  Random mods can clash, so a pot may not start.
- New: delete an instance's copy in Google Drive, from the Library's Cloud view or its
  Cloud Sync settings. **Update all your computers to 2.2.0 first**, as older launchers
  can upload it again.
- New: choose a picture as an instance's icon, in its Settings tab under About.
- Fixed: an instance whose sandbox was switched off in 2.1.1 looked changed to the sync.

## 2.1.2 — 2026-12-31

- Fixed: "Sandbox all instances" could leave out an instance that you never switched
  yourself, after it was saved by 2.0, also on another computer that syncs it.
- **An instance that you switched off in 2.0 or 2.1.0** now follows "Sandbox all
  instances". Switch it off again in its Settings tab if it must stay out.
- Fixed: "Sandbox all instances" went back to off without a message when the launcher
  could not read its settings. It is now on after that, and a message tells you.
- New in 2.1.0: "Sandbox all instances", at the end of Instance Defaults in Settings.
- Since 2.1.0, **copy and paste do not work in sandboxed games** until you turn on
  "Allow copy and paste" in the instance's Settings tab. Mods can then use it too.
- New since 1.7.5: an instance's game can run in a sandbox. Read the notes of 2.0.0
  before you turn it on.

## 2.1.1 — 2026-12-31

- Fixed: "Sandbox all instances" could leave out an instance that you never switched
  yourself, after it was saved by 2.0, also on another computer that syncs it.
- **An instance that you switched off in 2.0 or 2.1.0** now follows "Sandbox all
  instances". Switch it off again in its Settings tab if it must stay out.
- Fixed: "Sandbox all instances" went back to off without a message when the launcher
  could not read its settings. It is now on after that, and a message tells you.
- New in 2.1.0: "Sandbox all instances", at the end of Instance Defaults in Settings.
- Since 2.1.0, **copy and paste do not work in sandboxed games** until you turn on
  "Allow copy and paste" in the instance's Settings tab. Mods can then use it too.
- New since 1.7.5: an instance's game can run in a sandbox. Read the notes of 2.0.0
  before you turn it on.

## 2.1.0 — 2026-12-30

- New: "Sandbox all instances" in Settings, at the end of Instance Defaults, runs the
  games of all instances in the sandbox, also of new ones. It is off by default.
- An instance that you switch on or off in its own Settings tab keeps that choice. If
  you once switched the sandbox on and off again in 2.0, switch it off once more.
- Fixed: a mod in the sandbox could read what you had copied, such as a password, and
  replace it. The sandbox now keeps the clipboard from the game.
- **Copy and paste no longer work in sandboxed games** until you turn on "Allow copy
  and paste" in the instance's Settings tab. Mods can then use the clipboard too.
- New since 1.7.5: an instance's game can run in a sandbox. Read the notes of 2.0.0
  before you turn it on.

## 2.0.1 — 2026-12-29

- Fixed: an installer of Forge or NeoForge that prints errors without end could use up
  the computer's memory and fill the launcher's log.
- Fixed: one more invisible character in file names could change the order of the text
  in the launcher's log.
- New since 1.7.5: an instance's game can run in a sandbox. Read the notes of 2.0.0
  before you turn it on.

## 2.0.0 — 2026-12-29

- New: run an instance's game in a sandbox, so a malicious mod can do less harm. It
  is off by default. Turn it on in the instance's Settings tab, and back up worlds you
  care about first.
- A sandboxed game can change only its own instance. It cannot open your other
  files, other instances, saved passwords or other programs.
- Choose what it may connect to. Standard allows the whole internet, Strict only
  the sites Minecraft and the mod loaders need, and Custom also your own list.
- To join a server with Custom, add its address first. Add the port too if it is not
  the usual one, such as play.example.org:25570.
- Strict and Custom do not support voice chat mods. With Standard they have not been
  tried yet. Sandboxed mods can use your microphone.
- If the sandbox cannot be set up, the game does not start. You can turn the sandbox
  off again at any time. It has only been tried on Windows 11.
- The installers of Forge and NeoForge now always run in a sandbox where the
  computer supports it.
- Update all computers that sync an instance. Launcher 1.7.5 turns its sandbox off when
  it saves it, and betas cannot use an address with a port.
- A modpack that would unpack to a huge size is now refused before it fills the disk.
- Fixed: an instance's sync settings could jump back to the old choice when changed
  right after the Settings tab was opened.
- Fixed: names of files and messages of installers could look like the launcher's own
  entries in its log.
- If you used the sandbox in 2.0.0-beta.1, look through the folders of those instances
  once and delete links to other folders that you did not make.

## 2.0.0-rc.2 — 2026-12-29

- **This is the last release candidate:** 2.0.0 follows if no serious problem turns up.
  The sandbox for an instance's game is off by default. Back up worlds you care about
  before you turn it on.
- If you used the sandbox in beta 1, look through the folders of those instances once
  and delete links to other folders that you did not make. The launcher no longer warns
  about them. Later versions remove such links themselves.
- With Custom, websites are reached only at ports 80 and 443 since the first release
  candidate. For another port, add it to your entry, such as example.org:8443. Betas
  dropped it when you saved.
- Betas cannot use an entry with a port. Update all computers that sync the instance.
- The settings now say for every network level that sandboxed mods can use your
  microphone.
- Fixed: a sandboxed mod might still have written made-up lines into the launcher's
  log, through links that it made.

## 2.0.0-rc.1 — 2026-12-29

- **This is a release candidate:** 2.0.0 follows if no serious problem turns up. The
  sandbox for an instance's game is off by default. Back up worlds you care about
  before you turn it on.
- With Custom, a Minecraft server is now reached only at port 25565. If yours uses
  another one, add it to your entry, such as play.example.org:25570.
- Sandboxed mods can use your microphone, as voice chat needs it. The settings now say
  so. No voice chat mod has been tried yet.
- If a sandboxed game of beta 1 ended together with the launcher, the next launch lists
  the links to other folders that it may have left.
- Fixed: a sandboxed mod could write made-up lines into the launcher's log.

## 2.0.0-beta.4 — 2026-12-29

- **This is a beta** of the sandbox for an instance's game, which is off by default.
  Back up worlds you care about before you turn it on.
- Fixed: after an update from beta 1, the launcher could remove links to other folders
  that you had made in an instance. The files behind them were not touched.
- With Custom, a sandboxed game can now only open websites and join servers of
  Minecraft 1.7 or later on your list. Mods could get around the list before.

## 2.0.0-beta.3 — 2026-12-29

- **This is a beta:** the sandbox is complete but not yet tried on many computers.
  Back up worlds you care about before you turn it on.
- New: run an instance's game in a sandbox, so a malicious mod can do less harm. It
  is off by default. Turn it on in the instance's Settings tab.
- A sandboxed game can change only its own instance. It cannot open your other
  files, other instances, saved passwords or other programs.
- Choose what it may connect to. Standard allows the whole internet, Strict only
  the sites Minecraft and the mod loaders need, and Custom also your own domains.
- Strict and Custom do not support voice chat mods. With Standard they have not been
  tried yet. To join a server with Custom, add its address first.
- If the sandbox cannot be set up, the game does not start. You can turn the sandbox
  off again at any time. It has only been tried on Windows 11.
- The installers of Forge and NeoForge now always run in a sandbox where the
  computer supports it.
- Launcher 1.7.5 turns an instance's sandbox off when it saves that instance on
  another computer. Update all computers that sync it.
- A modpack that would unpack to a huge size is now refused before it fills the disk.
- Fixed: an instance's sync settings could jump back to the old choice when changed
  right after the Settings tab was opened.

## 1.7.5 — 2026-12-28

- **Before you update:** let 1.7.4 finish its sync on every computer. Then update
  all of them, as this version does not sync with older ones.
- The first computer to sync fills the new place in Google Drive. The others ask
  once for each instance which version to keep, so nothing is replaced unasked.
- Cloud Sync now keeps its files in a hidden folder of your Google Drive, so they
  no longer show up between your own files. Sign out and in again for this in
  Settings → Cloud Sync.
- The old "Yaminabe Launcher" folder stays in your Google Drive. Delete it
  yourself once all your computers sync with this version.
- "Sync now" is now left of the play button. The Activity list shows how the sync
  went.
- The folders to sync are in groups that open and close. One click ticks or
  clears a whole group, or everything.
- The Description tab shows a modpack's page from CurseForge or Modrinth, below
  your own description.
- Fix: a failed modpack upgrade after you put your settings back could lose
  them at the next upgrade.
- Fix: trying missing mods again could replace or delete a mod that you had
  added by hand or that the modpack had changed.
- Fix: a file that a modpack changes itself could stay the original one on a
  computer that got the modpack through the sync.
- Fix: a modpack that was upgraded on another computer during its first sync
  here could miss the new version's settings.

## 1.7.4 — 2026-12-28

- Settings → Cloud Sync is easier to use. It shows your Google account and how
  full your Google Drive is, and folders are ticked in a list.
- After the Google sign-in, the browser says clearly whether it worked and what
  to do next.
- An instance from Google Drive now arrives also when its modpack cannot be
  downloaded. The launcher tries the modpack again at the next launch.
- When mods of a synced modpack are missing, only those are downloaded again.
  Before, a mod that you had added by hand could be deleted.
- A synced modpack's new config files now arrive also if `config` is not synced.
  Files that you already have stay as they are.
- A world of a CurseForge modpack that failed to download is tried again at the
  next upgrade.
- Fix: after a modpack upgrade that failed, the next one could lose your changed
  settings instead of keeping them.
- Fix: a new instance from Google Drive could stay on the computer without its
  worlds when the download broke off.
- Fix: after you chose between two versions of an instance, launchers up to
  1.7.1 could still sync it without its mods.

## 1.7.3 — 2026-12-28

- **Update the launcher on all your computers.** Once this version has uploaded
  an instance, 1.7.1 and older no longer sync it, and ask for an update.
- Library → Cloud lists the instances in your Google Drive that are not on this
  computer. "Sync" brings one here.
- A modpack that is new on a computer is installed from CurseForge or Modrinth
  first, and then gets what Google Drive holds.
- Cloud Sync now includes worlds, mods, config, resource packs, shader packs,
  screenshots, `options.txt` and the other files directly in an instance's
  folder. Other folders, such as `kubejs`, are left out until you tick them.
  Instances that were synced before keep their folders.
- Settings → Cloud Sync has a list of folders to leave out at first.
- An instance from a modpack leaves its mods and resource packs out of the sync
  at first. Another computer downloads them from CurseForge or Modrinth.
- The launcher asks before it starts a synced modpack without mods that it could
  not download, and names them. It tries to download them again first.
- A modpack upgrade leaves your worlds alone, also one that came with the pack.
- A modpack upgrade keeps your changed settings that it replaces. Put them back,
  or undo that, under "Modpack Settings" in the instance's settings.
- The launcher warns before a launch if another computer has not finished
  uploading the instance.
- When the launcher cannot tell whether the last game is closed, it asks before
  it launches a synced instance.
- The sync after a game no longer gives up after one slow answer.
- A folder that is a link to another place is left out of the sync for every
  computer.
- Fix: a sync could go ahead while the game was still running after the
  launcher closed unexpectedly.
- Fix: renaming a folder only in upper and lower case made every sync see a
  change.

## 1.7.1 — 2026-12-27

- Fix: after the launcher closed unexpectedly, a synced instance could refuse to
  start because its game seemed to be still running.
- Cloud Sync asks first when an instance has folders of its own that would be
  mixed with those from Google Drive.
- A synced folder that is a link to another place is left as it is, and is no
  longer replaced or uploaded.
- Fix: a sync without the mods folder could replace this computer's mod list
  with that of the other computer.
- A launch no longer waits long for Google Drive when the connection is bad.

## 1.7.0 — 2026-12-27

- New: Cloud Sync keeps instances in sync between your computers through your
  own Google Drive. Sign in under Settings → Cloud Sync, then switch it on for
  single instances or for all of them.
- A synced instance downloads what is newer before each launch, and uploads
  what changed after the game ends. "Sync now" does both at any time.
- Choose for each instance which of its folders are synced, such as worlds,
  configs and mods. Folders that only some modpacks have, such as `kubejs`, are
  included at first. Screenshots and backups are not.
- The Library lists instances that are only in Google Drive, with a button to
  download them.
- If an instance changed on two computers, or seems to be running on another
  one, the launcher asks what to do first. A replaced version is kept as a
  backup.
- Security: close two rare gaps in how 1.6.5 sets aside an `instance.json` left
  by a modpack, one of them with an Instance Root shared between computers. The
  file is now moved to `.launcher/unused-instance.json`.

## 1.6.5 — 2026-12-25

- Security: an `instance.json` that a modpack left in an instance's folder
  before 1.6.4 is renamed to `instance.json.unused`, so that it can't become
  the instance's settings later.
- An error while reading a drive can no longer replace an instance's settings
  with such a file.

## 1.6.4 — 2026-12-25

- Security: modpacks can no longer put their own `instance.json` into an
  instance's folder. In rare cases that 1.6.3 did not cover, it could still
  become the instance's settings.

## 1.6.3 — 2026-12-25

- Security: a modpack's own `instance.json` can no longer become an instance's
  settings when its install fails or is cut short.
- Security: also refuse the other short name that Windows can give the
  launcher's folder of an instance.

## 1.6.2 — 2026-12-24

- Security: stop modpacks from changing the launcher's own files of an instance,
  such as its Java path, through the folder's short name on Windows.

## 1.6.1 — 2026-12-24

- Keep the reason on the Library page when the Instance Root cannot be opened,
  with a button to try again, instead of an empty library or old instances.

## 1.6.0 — 2026-12-24

- Explain what to do when a sync app has not downloaded a file, or when another
  program has it open.
- Say why an instance, the library or a mod list could not be loaded, and when
  a mod could not be switched on or off.
- Mention in Settings that the Instance Root can be a folder that OneDrive,
  Dropbox or Google Drive syncs, to play on several computers.
- Start also when the Instance Root's drive is missing, such as one that a sync
  app provides.

## 1.5.3 — 2026-12-24

- Keep warning other computers about a running game also when the launcher
  crashed just after starting it.

## 1.5.2 — 2026-12-24

- Keep warning other computers about a game that still runs after the launcher
  crashed, also with a custom Java or while a sync app uses the launcher's file.
- Bring the open launcher to the front when you start it a second time, instead
  of opening another one.
- Always show the new version after a modpack upgrade, also when you launch the
  instance just as the upgrade finishes.

## 1.5.1 — 2026-12-24

- Stop warning that an instance runs on another computer after its game ended,
  when a sync app or antivirus was using the launcher's file at that moment.
- Clear that warning when the launcher starts again after a crash or a Windows
  restart during a game, unless the game is still running.
- Never leave a library, asset list or native file cut off when the launcher
  crashes while saving it, which made every later launch fail.
- Show the new version after a modpack upgrade that finishes while the launcher
  asks whether to launch an instance running on another computer.

## 1.5.0 — 2026-12-24

- Play the same instances on several computers by putting the Instance Root
  in a folder that OneDrive, Dropbox or Google Drive syncs.
- Install a missing Minecraft version or mod loader when you launch an
  instance that came from another computer.
- Install Quilt again, which failed because its server refused the request.
- Install a mod loader without Java on the computer; the launcher uses its own.
- Use the recommended Java when the one chosen for an instance is not on this
  computer.
- Warn before launching an instance that another computer is running, so its
  world is not saved from two places at once.
- Leave an install that another computer is still running alone, instead of
  removing it as interrupted.
- Minimize the launcher instead of quitting when you close it during a game or
  a modpack upgrade, so other computers still see the game and the upgrade ends.
- Fetch the Minecraft version list again when it could not be fetched at
  startup, instead of showing no versions until a restart.

## 1.4.3 — 2026-12-23

- Keep a mod you turned off turned off when a modpack upgrade could not
  download its new version and you link that file by hand.

## 1.4.2 — 2026-12-23

- Repair a Forge jar for Minecraft 1.12.2 or older that an older launcher
  version left damaged, the next time an instance or modpack installs it.
- Show at once when FTB's list of mod loader versions cannot be read, instead
  of waiting for Forge's site first.
- Say that a hung installer was stopped, also when stopping it fails.
- Keep only the files not linked yet after linking mods by hand fails
  partway, so linking again doesn't report the others as matching no mod.
- Remove the folder that a failed Forge 1.13+ or NeoForge install of 1.4.0
  left in the versions folder, the next time that version is installed.

## 1.4.1 — 2026-12-18

- Finish a Forge 1.13+ or NeoForge install while an antivirus scans its
  version file, and install a Forge version again when that file is damaged.
- Show Forge's builds in the create wizard without waiting long for Forge's
  site, and say an installer could not be downloaded instead of not found.
- Keep a disabled mod off after a failed Modrinth modpack upgrade, also when
  its new version has a new file name, and never keep a wrong build of it.
- Save the mods you link by hand before one that fails, and show them.
- Keep the instance that the play button starts when Settings are saved after
  a launch.
- Keep the window responding while a save waits for another program.
- Show a warning when removing or switching an account cannot be saved.
- Report a broken instance under a new Instance Root even when one with the
  same folder name was reported before, and again after it breaks again.

## 1.4.0 — 2026-12-17

- Start Minecraft 26.x with your own garbage collector in JVM arguments. Your
  arguments now replace Mojang's default ones instead of being added to them.
- Keep a JVM argument in double quotes in one piece, so a path with spaces no
  longer stops the game from starting.
- Start the create wizard at the Forge build that Forge recommends, instead of
  the newest one.
- Stop the real Java when a mod loader installer runs for too long. With
  Oracle's Java it kept running, and could break the next install.
- Stop asking for resource and shader packs that a CurseForge instance already
  has. An instance from an older release may still ask once.
- Keep a disabled mod off when a Modrinth modpack upgrade fails and is tried
  again.
- Report instances that cannot be loaded right after Instance Root is changed.
- Keep an account, with its tokens, when removing it cannot be saved, and leave
  no token behind when a sign-in fails.
- Keep every settings file that cannot be read, named by time such as
  settings.json.1797490800.bak. A second one replaced the first.
- Prevent two saves at the same moment from damaging settings or an instance,
  and try a save again when another program, such as an antivirus, blocks it.
- Run a Forge 1.13+ or NeoForge install again when it stopped while its last
  file was written, accept every checksum Forge lists for a library, and say
  when an install failed because Forge's version list could not be read.

## 1.3.4 — 2026-12-17

- Keep a disabled mod off when a CurseForge modpack upgrade fails and is tried
  again, and keep a mod that the upgrade itself added from the pack's files.
- Stop asking again for a resource or shader pack on every upgrade after you
  already linked it.
- Stop a mod loader installer that runs for more than 15 minutes. Every later
  install waited for it until the launcher was restarted.
- Ignore mod loader versions that arrive late for another Minecraft version.
  On a slow connection, the create wizard could still use one of them.
- Show instances whose category is "Default" in Library. They were in no tab.
- Update Library when Instance Root is changed, instead of showing the old
  folder's instances until a restart.
- Keep an account out of the list when its sign-in could not be saved.
- Let only one file be selected with "Choose file…", and keep the "Link files"
  window from opening by itself after the last file is linked.

## 1.3.3 — 2026-12-17

- Choose a file for a mod that CurseForge no longer serves, with the new
  "Choose file…" button. Its name no longer has to match, and a resource pack
  or shader pack goes to its own folder instead of mods.
- Fix CurseForge modpack upgrades that left two copies of a mod, turned a mod
  you had disabled back on, or deleted a mod that the new version ships.
- Download Java again when its java.exe is missing, for example after an
  antivirus removed it. Every launch failed until its folder was deleted.
- Keep saved instance settings when the Settings tab is opened again. It
  showed the old values, and the next save wrote them back.
- Show an error when a Microsoft account cannot be saved after signing in.
  The launcher said it was signed in, and the account was gone after a restart.
- Install one game and mod loader at a time. Two installs at once could break
  each other, so the second one now waits.
- Wait for the mod loader versions to load before an instance can be created.
  The wizard could install a version meant for another Minecraft version.

## 1.3.2 — 2026-12-17

- Stop a download that stalls. After 60 seconds without data it fails with an
  error, instead of keeping the instance busy until the launcher restarts.
- Finish a Java download that was cut short. The launcher used the incomplete
  runtime, so the game crashed on every start until its folder was deleted.
- Remove the old copy of a mod that a CurseForge modpack ships in its
  overrides when an upgrade replaces it, and keep one that moved into them.
  An instance installed by an older release is tracked from its next upgrade.
- List a mod as failed when CurseForge no longer serves its file. Installs and
  upgrades finished without it and said nothing.

## 1.3.1 — 2026-12-17

- Use the Memory and JVM arguments settings when the game starts. JVM
  arguments were never passed, and for some versions Memory was replaced by
  Mojang's default. An instance's own values win over the global ones.
- Run a Forge 1.13+ or NeoForge install again after it stopped halfway. The
  launcher took it as installed, and every launch of that version failed. A
  version left half installed by an older release has to be deleted from the
  versions folder once.
- Stop the window from going blank when a page or dialog closes before its
  work finishes, such as leaving Library while a new instance installs.
- Save settings, instances and accounts in full or not at all, so a crash or
  power loss during a save no longer empties the file.
- Keep a settings file that cannot be read as settings.json.bak, instead of
  overwriting it with the defaults on the next save.
- Install Forge when its version list cannot be downloaded, for every
  Minecraft version except the few whose Forge needs it, such as 1.7.10.

## 1.3.0 — 2026-12-16

- Install Forge 1.7.10 again. Two of its libraries have no checksum file on
  Forge's server, so the install stopped and every later launch failed.
  Instances it broke are repaired on their next launch.
- Install CurseForge and Modrinth modpacks made for Forge 1.7.10, 1.8.9, 1.10
  and other older Forge versions, instead of failing to find their installer.
- List mod loader versions newest first, so the create wizard starts at the
  newest build. For Forge 1.7.10 it picked a pre-release that could not be
  installed.
- Open on a PC where the launcher has never run. It closed at once when it
  found no settings file.
- Keep a carriage return inside a very long log line when the 1 MiB cut
  falls a few characters after it. 1.2.15 only kept one right before the cut.

## 1.2.15 — 2026-11-27

- Keep a carriage return inside a very long log line where the 1 MiB cut
  falls right after it. Since 1.2.14, it was dropped.
- Stop output that is just a carriage return, followed by a pause, from
  showing as an empty line.
- Drop the carriage return that some progress output writes before each
  update, instead of showing it at the start of the line.

## 1.2.14 — 2026-11-27

- Keep another program's very long output line out of a log line the game
  was writing at the same time. Since 1.2.13, its rest could be joined to it.
- Read a log line whole when the 1 MiB cut of a very long line falls inside
  the marker that ends its message, instead of showing it as raw lines.
- Stop a stray carriage return from appearing at the start of a line after
  output ending in one, such as a progress bar, goes quiet.

## 1.2.13 — 2026-11-27

- Count the 5 seconds of quiet output from the last thing the game printed.
  Since 1.2.12, a line that arrived slowly could be cut in two even though
  the output never went quiet.
- Keep characters such as Japanese text, and line breaks, whole where a very
  long line is shown in parts.
- Keep a very long message line in one piece within its log line, instead of
  breaking it every 1 MiB.
- Show a huge unfinished log line once it passes 8 MiB, instead of holding it
  in memory.

## 1.2.12 — 2026-11-27

- Show a line the game stopped writing halfway once its output goes quiet,
  instead of hiding it until more output arrives or the game exits.
- Wait 5 seconds of quiet output, not 1, before treating a log line as cut
  off. A long pause in a big modpack while the game was writing a long error
  could break it into raw lines.
- Show output that never ends its line, such as a progress bar, in parts,
  instead of holding it in memory for the whole session.

## 1.2.11 — 2026-11-27

- Keep the launcher responsive when the game prints one very long line. 1.2.10
  fixed reading the log entries in such a line, but finding where the line
  ended could still take many seconds.
- Show the rest of the game's output when it stops in the middle of a log
  line, for example a crash report printed after the game crashed while
  writing one. Until now, that output could stay hidden until the game exited.

## 1.2.10 — 2026-11-27

- Keep the game's log lines readable when something else prints on the same
  line right after one, instead of showing that line as raw XML.
- Keep the play page's log updating when a log line is cut off in the middle.
  Until now, everything after it could be held back until the game exited.
- Keep other output printed while the game is writing a log line, even when it
  starts with `<`.
- Keep the launcher responsive when the game prints a very long line full of
  log entries.
- Stop following new log lines when you scroll up with text selected. Since
  1.2.9, the log could jump back to the bottom while you were reading.

## 1.2.9 — 2026-11-26

- Keep output that something else prints while the game is writing a log
  line. Since 1.2.8, such output could go missing from the play page's log.
- Keep a log message whole when it contains the text `</log4j:Event>`, instead
  of showing an empty line and the rest of the message as separate lines.
- Search the log once you stop typing, so typing no longer lags with 100,000
  lines shown.
- Keep following new log lines after you select text near the bottom of the
  log. Since 1.2.8, the log could stop following until you scrolled down.

## 1.2.8 — 2026-11-26

- A new app icon: a pot of dark broth with mods sinking into it.
- Keep only the latest 100,000 lines of a game's log on the play page, so a
  long session no longer slows the launcher down or keeps using more memory.
- Choose how many of the latest log lines the play page shows: 1,000, 10,000
  (the default) or 100,000.
- Show each line of the game's log as `latest.log` does, with its time,
  thread and level, coloured by level. A crash's stack trace stays with the
  line that reported it. This works for vanilla, Forge, NeoForge, Fabric and
  Quilt.
- Hide Debug, Info, Warn or Error lines, and search the log, from the play
  page.
- Keep your place and your text selection in the log while new lines arrive.

## 1.2.7 — 2026-11-13

- Wait only once as long as Microsoft asks when it turns the sign-in dialog
  away for checking too often. Since 1.2.6, one such answer slowed every later
  check, for longer than the code lasts.
- Go back to the usual pace within a few checks after a short network drop in
  the sign-in dialog.

## 1.2.6 — 2026-11-11

- Never check with Microsoft sooner than it asks in the sign-in dialog. Since
  1.2.5, after Microsoft had asked several times for fewer checks, the dialog
  could check sooner than asked.
- Wait as long as Microsoft asks when it turns the sign-in dialog away for
  checking too often.
- Keep the sign-in dialog open when the computer's clock changes, for example
  when it is corrected over the network. Until now, a clock change could end
  the sign-in as expired right after the code appeared.

## 1.2.5 — 2026-11-09

- Check with Microsoft less often in the sign-in dialog while it is being
  turned away, for example for asking too often, and go back to the usual
  pace once it answers again. Since 1.2.4, the dialog kept asking at full
  pace.
- Close the sign-in dialog within a second when you cancel it or its code
  expires, and say that the code expired rather than that something went
  wrong.
- Show a player name changed on minecraft.net even when the launcher cannot
  save it to disk.

## 1.2.4 — 2026-11-09

- Show a player name changed on minecraft.net once a launch has found it, too,
  in the navigation bar and in Settings. Since 1.2.3, only the check when the
  launcher starts did.
- Keep the sign-in dialog checking with Microsoft at the pace it asks for.
  Until now, each check came a little later than the last, so after a couple
  of minutes the dialog could take half a minute to notice you had signed in.
- Say in a launch's log when the account was removed or signed in again while
  the launch renewed its sign-in, so the renewal was not saved.

## 1.2.3 — 2026-11-09

- Show a player name changed on minecraft.net as soon as the launcher has
  checked the account, in the navigation bar and in Settings.
- Keep the sign-in dialog waiting when one of its checks with Microsoft gets
  no clear answer, instead of ending the sign-in. It still ends when the code
  expires.
- Say again, as before 1.2.2, that the sign-in could not start when Microsoft
  turns down the request for a code.
- Keep a launch from putting back an account you removed while it was
  starting, which then could not be used.

## 1.2.2 — 2026-11-09

- Mark an account in the navigation bar's account switcher whose sign-in has
  expired, or which does not own Minecraft: Java Edition, as Settings does.
  Point at the mark to read why. Until now, you found out when a launch failed.
- Check each account's sign-in once when the launcher starts, instead of every
  time you open Settings.
- Keep an account from being marked "Sign-in expired" when the reply that
  turned it down came from a proxy or a gateway, or made no sense, rather than
  from Microsoft or Minecraft. Such a reply now leaves the sign-in as it is.
- Give up on a sign-in request after 30 seconds, so a network that never
  answers can no longer hold a launch or a check for good.
- Keep a new player name even when the launcher cannot write to Windows'
  credential store.

## 1.2.1 — 2026-11-09

- Keep an account in Settings from being marked "Sign-in expired" again just
  after you sign it in again, when the check that Settings started on opening
  came back late.
- Offer "Sign in again" when Microsoft or Xbox Live turn a sign-in down with
  a reason the launcher cannot read. Until now, such a refusal was taken for
  a server that could not be reached, and a launch said to try again later.

## 1.2.0 — 2026-11-09

- Switch the account you play as from the right end of the navigation bar. It
  shows the selected player's head and name, and its menu, which opens upward,
  lists your accounts, adds a new one, or takes you to Settings.
- Mark an account in Settings → Accounts whose sign-in can no longer be
  renewed, and sign it in again from there. A launch that fails for this
  reason now tells you to do so.
- Stop a launch from waiting forever at the sign-in check on a network that
  never answers. After 10 seconds it goes ahead with the saved sign-in.
- Say again why Minecraft's servers turned a sign-in down when signing in or
  renewing fails at its last step. Since 1.1.0, the reason was left out.

## 1.1.0 — 2026-11-08

- Check your Microsoft sign-in with Minecraft's servers before each online
  launch, and renew it when they no longer accept it. Until now, a sign-in
  turned down before it was due to expire was handed to the game, which then
  could not join servers. A new player name is picked up on the way. When the
  servers cannot be reached, the launch goes ahead with the saved sign-in.
- Keep the launcher working when you close the upgrade dialog before its
  versions have loaded. Until now, it could stop responding.
- List each version once in the install, upgrade and add-mod dialogs. When a
  version was published while you scrolled, the last one of a page could show
  up twice.
- Keep a folder that is still installing out of the library when another
  program, such as an antivirus, holds its install marker open. Until now, it
  could show up as an instance that cannot be loaded.

## 1.0.4 — 2026-10-31

- Offer a button to try again in the install, upgrade and add-mod dialogs when
  their first versions fail to load, too. Until now, you had to close the
  dialog and open it again.
- Keep Install greyed out in the install dialog until there is a version to
  install. When none could be loaded, it looked usable but did nothing.

## 1.0.3 — 2026-10-19

- Keep the versions already loaded when loading more of them fails, in the
  install, upgrade and add-mod dialogs, and offer a button to try again.
- Keep the Back button in the add-mod dialog when a mod's versions cannot be
  listed, so you can return to the search.
- Add the mod you picked in the add-mod dialog. If you went back and picked
  another mod while the first one's versions were still loading, its list
  could fill with the first mod's versions, and Add installed that mod.
- Keep saying in the upgrade dialog that an instance is already on the
  newest version while more versions load, or when they fail to load.
- Keep the modpack tiles on Home and among your bookmarks the same size
  whether or not their pictures have loaded.
- Tell you about a folder left by an install that was cut short just as it
  started, as an instance that cannot be loaded, instead of hiding it. Delete
  the folder yourself to free its name.

## 1.0.2 — 2026-10-16

- Keep showing an instance in the library when its folder holds a file named
  .installing. Since 1.0.1, such a file hid the instance.
- Keep the version you picked in the install dialog. If you closed a modpack's
  dialog and opened it again before its versions had loaded, the earlier
  opening's list could reset your pick or show some versions twice.

## 1.0.1 — 2026-10-16

- Stop the library from deleting the folder of an install that has just
  started. If the library loaded at that exact moment, it could take the new
  folder for one left behind by an interrupted install.
- Show a modpack's own versions in its install dialog. If you opened another
  pack before the first one's versions had loaded, the dialog could list them,
  and install one under the second pack's name.

## 1.0.0 — 2026-10-15

- Show a small splash screen while the launcher starts, instead of an empty
  window that fills in as it loads.
- Show instances as cards built around their modpack's icon. A pack you install
  from the search keeps its icon from now on; other instances show their
  initials on the color of their mod loader. Point at a card to play it, read
  on it whether it is installing or running, and switch the library between
  these cards and a list.
- Bookmark a modpack from the search results and come back to it in the
  library, where a switch on the right turns from your instances to your
  bookmarks. A bookmark installs through the same dialog as a search result.
- Clear away the folder an install leaves behind when the launcher closes or
  crashes partway through, so its name is free again. Creating an instance by
  hand now cleans up after itself when it fails, too. Folders left this way by
  earlier versions stay where they are; delete one yourself to free its name.
- Create a new instance from a floating button at the bottom right of the
  library, which shows its label when you point at it.
- Turn the search, install and browse buttons into icons, and give the button
  that removes an account a proper size and a label.
- Show only the notes of the version you are running in What is new.

## 0.6.2 — 2026-10-10

- Tell you when an instance cannot be loaded. If an instance's settings file
  is missing or damaged, the launcher shows a notice at startup naming its
  folder, instead of the instance quietly disappearing from the library. The
  reason goes into the launcher's log, now kept in `%LOCALAPPDATA%\.yaminabe\logs`.
- Remove the Language and Theme settings, which never did anything. The
  launcher keeps following your system's light or dark preference.

## 0.6.1 — 2026-10-09

- Remove a mod's old version when a CurseForge upgrade brings a new version of
  it under the same file name and that download fails. Before, the old version
  kept loading while the Mods tab reported the new one as missing.

## 0.6.0 — 2026-10-09

- Update the launcher from inside it. Settings → Software Update checks for a
  new version, lists what changed, and installs it, restarting into the new
  version. The Settings button shows a dot when one is waiting, and the
  launcher checks once each time it starts.
- Keep a mod you turned off turned off when a modpack upgrade brings a new
  version of it under a different file name, on both CurseForge and Modrinth.
  Before, the new version came back on and your choice was lost.
- Tell a modpack's own `.disabled` files apart from mods you turned off, so an
  upgrade neither switches off a mod the pack means to be on nor deletes a file
  the pack ships beside it.

## 0.5.0 — 2026-09-07

- Keep a pack's own files and the record of them in step, so an upgrade removes
  what the new version drops and nothing else. A world, a config or an
  `options.txt` that arrived with a pack is yours once you have it, and is left
  alone even when a later version stops shipping it.
- Fetch a pack file that carries no checksum rather than keeping whatever
  already sits at that name, which could leave the previous version installed
  and report it as the new one. A file that cannot be fetched at all is reported
  for you to supply by hand.
- Keep a mod you turned off turned off through an upgrade, whether the pack
  lists it or ships it outright, and whether or not it carries a checksum.
- Refuse a pack path that tries to climb out of the instance or into the
  launcher's own records, on both CurseForge and Modrinth, rather than quietly
  rewriting it into one that stays.
- Offer a usable instance name when importing a pack whose own name cannot be a
  folder, and open the activity dock when an install fails immediately instead
  of appearing to do nothing.

## 0.2.0 — 2026-09-07

- Install a modpack from a `.zip` or `.mrpack` you already have, by choosing the
  file or dropping it onto the import step.
- Search and install modpacks from Modrinth, alongside CurseForge.
- Upgrade a Modrinth modpack in place. Saves and configs are kept, a mod you
  turned off stays off, and files the new version drops are removed.
- Fetch a pack's files a few at a time, counting them off as they land.
- Name a pack's mods after the projects they come from, so the Mods tab shows
  what a mod is rather than the name of its jar.

## 0.1.0 — 2026-09-03

- Track where every downloaded file came from, and record the mods of an
  instance in a per-instance mod list.
- Manage mods on manually created non-Vanilla instances: search, add, and
  enable or disable them from the Mods tab.
- Upgrade a CurseForge modpack in place, downloading only what changed and
  leaving saves, configs and hand-added mods untouched.
- Recover a file that could not be downloaded automatically by linking your own
  copy, with a shortcut to its download page.
- Search Modrinth alongside CurseForge.
- Replace the running and install sidebars with a single activity dock.
- Sign in with a Microsoft account.
