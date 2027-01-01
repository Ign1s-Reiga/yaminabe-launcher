# Yaminabe Launcher

<p align="center">
  <img src="src-tauri/icons/logo.svg" alt="" width="128">
</p>

> A Minecraft modpack launcher built around the spirit of *yaminabe* — throw a
> jumble of mods into the pot and see what comes out.

**Yaminabe Launcher** is a desktop application for creating, managing, and
running Minecraft modpack instances. *Yaminabe* (闇鍋, "dark hot pot") is a
Japanese party game in which everyone drops a random ingredient into a shared
pot in the dark — nobody knows what the result will taste like. The launcher
brings that same sense of surprise to modpacks: it assembles them from a random
mix of mods.

It is also a full instance launcher. It is a desktop app powered by
[Tauri 2](https://tauri.app/) with a Rust backend and a
[Leptos](https://leptos.dev/) (WebAssembly, client-side) frontend.

## Features

### Yaminabe
- Two or more players meet in a room that one of them opens. Each throws in as many
  random mods from Modrinth and CurseForge as they like, and all get the same modpack.
- The host's filters count for everyone: minimum downloads, kinds of mods, words in
  their names, and the most mods per player.
- The mods stay secret until you ask for them, or the game crashes or cannot start.
- See [docs/yaminabe.md](docs/yaminabe.md) for how players connect.

### Instances
- Create and manage multiple instances through a guided three-step wizard
  (creation method → name, Minecraft version & category → mod loader & version).
- Organize the library with category tabs.
- Per-instance settings: a dedicated Java runtime, memory allocation, extra JVM
  arguments, game window size, and a description.

### Mod loaders
- Vanilla, **Forge**, **NeoForge**, **Fabric**, and **Quilt**, installed
  automatically for the chosen Minecraft version (including pre-1.13 Forge
  runtime binpatching and the modern 1.13+ Forge/NeoForge post-processor
  pipeline).

### Launching
- One-click launch with automatic resolution of the version manifest,
  libraries, and asset index, downloading the recommended Mojang Java runtime
  when one isn't already present.
- Live, auto-tailing log viewer that surfaces stdout/stderr and captures crash
  reports when the game exits abnormally.
- **Run several instances at once** — different instances launch concurrently
  and appear in a slide-out *Running* sidebar where you can jump to each one's
  live logs, stop it, or relaunch it. Launching the same instance twice is
  prevented.
- An **Instant-Play** button in the navigation bar relaunches your most recent
  instance, with an online/offline toggle.

### Accounts & play modes
- Sign in with a Microsoft account via a QR code / device code flow.
- **Online** play uses the selected account; **Offline** play skips sign-in.
- Account credentials are kept in the operating system's keyring.

### Library management
- From an instance you can play (online or offline), open its settings, open its
  folders (instance root, `config`, `mods`, `resourcepacks`, `saves`) in the
  system file manager, or delete it with a confirmation step. Launching and
  deletion are mutually exclusive, so an instance can't be removed mid-launch.

### Statistics
- An instance's page shows how long it was played in all.
- If you switch it on, the launcher also records each time you play. A page shows your play
  time by day, month and instance. The records stay on your computer.

### Cloud Sync
- Keep instances in sync between computers, before each launch and after the game.
  You choose the instances and their folders.
- They are kept in your own Google Drive, in a folder, also on a NAS or another network
  share, or on a WebDAV server such as Nextcloud.

### CurseForge
- Search for modpacks on CurseForge and install them directly into your library.

## Roadmap

- [x] Generate a modpack from a random assortment of mods.
- [x] Configure how many mods are thrown into a generated pack.
- [x] Filter the mod pool by category (e.g. API & Library, Technology, Magic).

## Installation

Work in progress...

## Privacy

The launcher has no server of its own and no tracking. See [PRIVACY.md](PRIVACY.md) for what
it keeps on your computer and what it sends to which services.

## License

This software is distributed under the MIT License.
See the [LICENSE](LICENSE) file for details.
