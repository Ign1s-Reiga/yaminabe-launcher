# CLAUDE.md

This file provides STRICT guidance to Claude Code when working with this repository.
Follow these rules to minimize unnecessary context usage and avoid scanning the entire project.

## Architecture Overview

**Yaminabe Launcher** is a Tauri 2.x desktop app for managing game modpacks. It uses a four-crate workspace:

- **`src-shared/`** — Wire types shared by both ends of the IPC boundary (no Tauri, no Leptos)
- **`src-tauri/`** — Rust backend, Tauri window management, IPC commands (`#[tauri::command]`)
- **`src-sandbox-agent/`** — Windows library that `src-tauri/build.rs` builds in, loaded into a sandboxed game's Java (see docs/sandbox.md)
- **`src-ui/`** — Frontend compiled to WebAssembly via Trunk; uses the **Leptos 0.8** reactive framework in CSR mode

### Frontend Stack

| Concern      | Library                                                                            |
|--------------|------------------------------------------------------------------------------------|
| UI framework | Leptos 0.8 (CSR)                                                                   |
| Icons        | phosphor-leptos (see docs/phosphor-leptos.md)                                      |
| CSS-in-Rust  | `bamboo-css-macro` (local crate at `../../bamboo-css/`), `styled!` macro           |
| Global theme | `src-ui/styles.css` (CSS custom properties, light/dark via `prefers-color-scheme`) |
| Tauri IPC    | `wasm-bindgen` + `wasm-bindgen-futures`                                            |

### Project Structure

```
src-shared/src/
├── lib.rs
├── error.rs                 # `Error` enum + thiserror impls + Serialize for the wire
├── datatypes.rs             # InstanceMeta, AppSettings, ModLoader, ModpackInfo, …
├── ipc.rs                   # Tauri event payloads (LogLine, InstallProgress)
└── version_manifest.rs      # Unified Mojang version JSON: covers vanilla /
                             # Forge / NeoForge / Fabric / Quilt manifests in one
                             # `ClientManifest`. Era-specific fields are Option-
                             # /default-tolerant; skip_serializing_if keeps re-
                             # serialised output close to the original shape so
                             # the V1 install path can round-trip the manifest.

src-tauri/src/
├── lib.rs                   # Tauri init, AppState, IPC handler registration
├── main.rs
├── archive.rs               # Pack / unpack one folder of an instance as .tar.gz
├── sandbox/                 # Runs a game or an installer step sandboxed (see docs/sandbox.md)
│   ├── mod.rs               # `Sandbox`: for_game / for_installer, spawn; `Process`
│   ├── windows.rs           # `Container`: AppContainer, permissions, job, pipe
│   ├── unsupported.rs       # `Container` of the systems without one
│   ├── relay.rs             # `Allowed`: which domains a game may reach, and its connections
│   ├── links.rs             # Removes the links that a sandboxed game left
│   └── Probe.java           # Tests only: what a malicious mod would try
├── job.rs                   # `Job`: one instance's long work, shown in the activity dock
├── http_utils.rs            # Shared HTTP+sha1: download_resource,
│                            # fetch_and_verify, verify_sha1, download_from_maven
├── cloud/
│   ├── storage.rs           # `Storage`: Google Drive, a folder or WebDAV; the names and IDs
│   │                        # that the last two share
│   ├── drive.rs             # Google Drive files: list, folders, upload in parts, download
│   ├── folder.rs            # `LocalFolder`: a folder on a drive or a network share
│   ├── webdav.rs            # `WebDav`: a folder on a WebDAV server
│   ├── http.rs              # Repeats and resumed downloads of Google Drive and WebDAV
│   ├── fake.rs              # Tests only: a Google Drive in memory, a WebDAV server
│   ├── google.rs            # Google Drive sign-in with the built-in OAuth client:
│   │                        # browser + loopback listener, which answers with
│   │                        # sign_in_page.html
│   ├── registry.rs          # Cloud folder: registry.json, revisions' manifests, cleaning
│   └── sync/                # Sync of one instance
│       ├── mod.rs           # `SyncRun`: decides between upload, download and asking
│       ├── state.rs         # `SyncState`: .launcher/sync.json and the sync settings
│       ├── folders.rs       # `Folders`: a checked list of what is synced
│       ├── fingerprints.rs  # `Fingerprints`: what tells that something changed
│       ├── transfer.rs      # `Transfer`: upload, publish, download of a revision
│       └── swap.rs          # `Swap`: puts a download in place, or undoes it
├── yaminabe/                # A modpack of random mods for two or more players
│   ├── mod.rs               # `Sites`: the real mods to draw from; installs what a room served
│   ├── draw.rs              # Draws random mods that pass the recipe's filters, with what they need
│   └── room.rs              # `Room`: the host's listener and the guests' connections (JSON lines
│                            # over TCP), which keep one `Table` the same for all players
├── commands/                # `#[tauri::command]` handlers
│   ├── mod.rs
│   ├── bookmark.rs          # Bookmarked modpacks (bookmarks.json): get / add / remove
│   ├── cloud.rs             # Google Drive: sign in / out, check; choice of the storage;
│   │                        # sync_instance, the syncs around a launch, the sync settings,
│   │                        # delete_cloud_instance,
│   │                        # the cloud's instances and their download
│   ├── instance.rs          # create_instance, get_instances, save_instance_settings,
│   │                        # modpack icons (.launcher/icon.*), the locked install
│   │                        # marker (.launcher/installing) + interrupted-install cleanup
│   ├── java.rs              # Local Java detection + Mojang JRE download
│   ├── minecraft.rs         # Mojang version-manifest-v2 fetch + cache
│   ├── modfile.rs           # Bridge to mod_repo: search, files, install, download
│   ├── settings.rs          # get/save AppSettings, pick_folder, subfolder helpers
│   ├── statistics.rs        # Play time: an instance's on each computer (instance.json) and, if switched on,
│   │                        # each session (play_sessions.json)
│   ├── yaminabe.rs          # Room commands: open, join, leave, settings, start; reveal_mods
│   ├── window.rs            # Startup splash (public/splash.html): close_splashscreen
│   │                        # shows the hidden main window once the frontend mounts;
│   │                        # closing it while an instance is busy only minimizes it
│   └── launch/              # launch_instance + kill_instance
│       ├── mod.rs           # Tauri command body + lifecycle
│       ├── manifest.rs      # load_manifest + merge_manifest (inheritsFrom)
│       ├── classpath.rs     # extract_natives, build_classpath, find_main_class_jar
│       ├── game_log.rs      # drain (stdout/stderr → log entries) + GameLogReader (log4j XML events)
│       ├── args.rs          # LaunchVars, substitute_vars, eval_rules, process_args
│       ├── running.rs       # Per-computer "running here" marker for synced instances
│       └── assets.rs        # Asset index sync against resources.download.minecraft.net
├── install_task/            # Per-loader install pipelines (vanilla + loader prep)
│   ├── mod.rs               # ensure_{vanilla,fabric,quilt,forge,neoforge} + ensure_libraries
│   ├── vanilla.rs           # Pre-download vanilla libraries + log4j config
│   ├── forge_v1.rs          # Pre-1.13 Forge: runtime binpatching (universal jar under libraries/)
│   ├── forge_v2.rs          # 1.13+ Forge / NeoForge: native PostProcessors pipeline
│   └── installer_archive.rs # Zip-read helpers for installer jars (one-shot reads
│                            # use `read_entry_*`; multi-entry loops call `open` directly)
└── mod_repo/                # External mod-repository clients
    ├── mod.rs               # Picks the site of a pack or file
    ├── site.rs              # `PackSite` trait: the steps of a modpack install / upgrade that
    │                        # every site shares; `PackTask`, `PackGame`
    ├── overrides.rs         # `Overrides`: the files a pack's zip holds itself
    ├── backup.rs            # `PackBackup`: the settings that the last upgrade replaced
    ├── description.rs       # A project's page from its site, as HTML that is safe to show
    ├── curseforge.rs        # CurseForge API: modpack search/files, modpack install,
    │                        # mod parallel download
    └── modrinth.rs          # Modrinth API: mod download by version id

src-ui/src/
├── main.rs                  # mount_to_body
├── app.rs                   # Router, install-sidebar wiring, navbar
├── ipc.rs                   # `call` / `call_noargs` / `on_event` wrappers around Tauri
├── curseforge.rs            # Frontend wrappers around CurseForge backend commands
├── accounts.rs              # `Accounts`: saved Microsoft accounts, the selected one and
│                            # each one's sign-in state,
│                            # shared by the navbar switcher and Settings
├── bookmarks.rs             # `Bookmarks`: the bookmarked modpacks + their IPC calls
├── play_time.rs             # A play time in words
├── pages.rs / pages/
│   ├── home.rs              # `/`
│   ├── library.rs           # `/library` — instances (Cards / List layouts) + category
│   │                        # tabs; side switch to Bookmarks (List / Cards layouts) and Cloud
│   ├── instance_detail.rs   # `/library/:id` — Description / Mods / Settings tabs
│   ├── play.rs              # `/library/:id/play` — runs the launcher, shows logs
│   ├── yaminabe.rs          # `/yaminabe` — open or join a room, its players and settings
│   ├── search.rs            # `/search` — CurseForge modpack search
│   ├── settings.rs          # `/settings`
│   ├── statistics.rs        # `/settings/statistics` — play time by day, instance and session
│   └── privacy.rs           # `/settings/privacy` — shows PRIVACY.md
├── components.rs / components/
│   ├── ui.rs / ui/          # Atomic UI primitives (Button, IconButton, BadgeIconButton, Modal,
│   │                        # Input, TabBar, Segmented, Skeletons)
│   ├── about.rs             # Settings' About: privacy policy, version, license, links
│   ├── account_switcher.rs  # Navbar's right-end account switcher (drop-up menu)
│   ├── activity_dock.rs     # Bottom-right floating dock (collapsible) listing
│   │                        # install jobs + running instances; also owns the
│   │                        # running-instance data model (RunStatus, registry,
│   │                        # start_launch / stop_instance) and InstallJob alias
│   ├── bookmark_toggle.rs   # Bookmark button shared by modpack cards and tiles
│   ├── card/                # Card components, grouped under one module
│   │   ├── instance_card.rs        # Library card for one instance, as a tile or a list
│   │   │                           # row: art (icon or initials), hover play, activity chip
│   │   ├── managed_notice_card.rs  # Read-only "managed by a modpack" notice
│   │   │                           # for the Mods tab (with upgrade action)
│   │   ├── pack_tile.rs            # Square-logo modpack tile (Home popular,
│   │   │                           # bookmark cards)
│   │   └── result_card.rs          # CurseForge modpack search-result card
│   ├── modal/               # Modal dialogs, grouped under one module
│   │   ├── create_modal/    # 3-step "create instance" wizard
│   │   │   ├── mod.rs       # Shell + `WizardState` (Copy bundle of RwSignals) +
│   │   │   │                # step routing + per-loader version prefetch
│   │   │   ├── step_method.rs  # Step 1 — pick creation method
│   │   │   ├── step_basics.rs  # Step 2 — name + MC version + category
│   │   │   └── step_loader.rs  # Step 3 — mod loader + loader version
│   │   ├── install_modpack_modal.rs  # CurseForge modpack install flow; any page
│   │   │                             # opens it via `ModpackInstaller`
│   │   ├── login_modal.rs   # Microsoft device-code login dialog
│   │   ├── storage_modal.rs # Sets up a storage for Cloud Sync: kind, then its settings
│   │   └── upgrade_modal.rs # CurseForge modpack upgrade flow
│   ├── cloud_library.rs     # Library's Cloud view: instances only in the cloud, with their sync,
│   │                        # and which local ones are there too
│   ├── delete_cloud_copy.rs # Button + confirmation that deletes an instance from Google Drive
│   ├── cloud_sync.rs        # Settings' Cloud Sync section: the storages that are set up, which
│   │                        # one is in use, what syncs unless an instance chooses itself
│   ├── instance_icon.rs     # An instance's icon with a button to choose another picture
│   ├── instance_sync.rs     # An instance's Cloud Sync: "Sync now" with which side to keep,
│   │                        # and the settings: switch, folders
│   ├── jvm_args_input.rs    # The "JVM Arguments" field: colours each argument by its kind
│   ├── log_viewer.rs        # Dark sticky-tail log box used by `play.rs`. Tail mode
│   │                        # only disengages on *upward* scrolls (downward events
│   │                        # during log bursts are racey); text selection pauses
│   │                        # auto-scroll until a window-level mouseup fires.
│   ├── open_in_file_manager.rs
│   ├── pack_backup.rs       # Instance settings: put back what a modpack upgrade replaced
│   ├── pack_description.rs  # Description tab: the modpack's page from its site
│   ├── sandbox.rs           # Sandbox switches of all instances and of one, network level, own domains
│   ├── pot.rs               # `Pot`: a yaminabe room's drawing, a piece for each mod thrown in
│   ├── recipe_form.rs       # A yaminabe's settings: version, loader, filters
│   ├── record_statistics.rs # Settings' switch for recording sessions, and the way to them
│   ├── pagination.rs        # Numeric pager with first/last/current ± 1 visible,
│   │                        # ellipsis gaps elsewhere
│   └── settings.rs          # SettingsSection / SettingsProp / SaveState scaffolding
└── styles.css               # Global CSS variables + font stacks
```

### CSS Styling Approach

1. **Global variables** — `src-ui/styles.css` defines `--color-*`, `--spacing-*`, and font stacks (Inter, Lexend, IBM Plex Sans JP).
2. **Scoped component styles** — Use `styled!` macro; the `bamboo-css-collector` pre-build hook (configured in `src-ui/Trunk.toml`) collects all styled macros into `src-ui/assets/bundle.css` at build time.
3. **Inline component CSS** — `css! { ... }` macro from `bamboo-css-macro` for ad-hoc styles.

See docs/bamboo-css.md to know how to use it.
Do NOT refactor styling unless explicitly requested.

### JSON Parse Strategy

- Use `serde_json`.
- Do not use `serde_json::Value` as type of parsed JSON.

### Rust Code Rules

- Do not use `let _ = ...` pattern to consume value.
- Inline comments (`//`) should be kept to 2-3 lines or less.
- Inline comments should not be used as separators.
- Documentation comments (`///`) can be any number of lines, up to 10 lines. However, fewer comments are preferable.
  - However, documentation comments (`//!`) for the entire source file should not be written.

### Formatting Prefrences
- **No Vertical Alignment**: Do not align values or assignments vertically. Avoid adding extra spaces before `=` or `:` to match the positioning of other lines.
- **Single Space Only**: Use only a single space around operators and after delimiters.
- **Newline at EOF**: Insert Newline at End of File.

### Tauri IPC Pattern

```rust
// Backend (src-tauri/src/lib.rs)
#[tauri::command]
async fn my_command(arg: &str) -> String { ... }

// Frontend (src-ui — via wasm-bindgen)
invoke("my_command", JsValue::from_serde(&args).unwrap()).await
```

## Git / GitHub Strategy

- Create a dedicated branch for each issue/feature before making any changes; never commit issue work directly to `main`. Work on two issues lives on two separate branches.
  - Name branches `<type>/<branch-name>`, where `<type>` is the Conventional Commits type (`feat`, `fix`, `refactor`, `perf`, `docs`, …) — e.g. `feat/instance-origin`.
- The commit message title should follow Conventional Commits guidelines.
  - Limit commit scopes to `ui`, `launch`, `auth`, `install`, and `shared`. Use the one that best applies.
  - Do not use a scope if none of these apply.
  - Do not apply scopes to the type in the PR title.
- The commit message description should be concise.
- Include only information relevant to the code changes; omit anything else.
- Reference the issue (e.g. `Closes #28`) in the PR description, not in commit messages.
- Please use `git` instead of `gh` for basic Git operations (i.e., everything you can do with the `git` command).
- Write a detailed description when opening a new Pull Request.
