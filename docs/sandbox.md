# Sandbox

A sandboxed instance's game runs in a place that it cannot get out of, so a
malicious mod can do less harm. The model is an attack such as fractureiser: a mod
that steals saved passwords and sign-ins, and infects other files to spread.

It is off by default. "Sandbox all instances" on the Settings page switches it on for all
instances without a choice of their own, which is made in the instance's Settings tab. The
steps of the Forge and NeoForge installers, which are also other people's programs,
always run in one of their own where the computer supports it.

## What a sandboxed game can do

| | |
|---|---|
| Read and write | its instance folder, a home and temp folder of its own |
| Read | Java, libraries, assets, versions |
| Nothing | the instance's `.launcher` folder, other instances, all other files, other programs, saved passwords, the registry |

The clipboard is refused too, until the user allows copy and paste for the instance.
Windows' container keeps it only from programs without a window in front, so on Windows
the job does. A mod can still empty it.

The network has three levels:

| Level | Allows | Notes |
|---|---|---|
| Standard | the whole internet | On a network that Windows treats as public, also other devices in it. No voice chat mod has been tried yet. |
| Strict | `STRICT_DOMAINS` | Only the ports 80 and 443. No UDP, no SRV records. |
| Custom | `STRICT_DOMAINS` and the user's own | As Strict, and Minecraft servers from 1.7 on, at port 25565 or the one that the user entered. A mod's own protocol only works with an address that the user entered, as does a server in the own network. |

What it does not protect: the microphone, which Windows also lets the container record
without a capability for it (tried on Windows 11), the instance's own worlds and settings, the Minecraft
session of the launch (mods need it, and can send it away where the network allows),
and against flaws in Windows or the graphics driver. A mod that was infected stays in
the instance, and goes with it through the Cloud Sync. An installer's steps can write
to all shared libraries.

Two rules hold everywhere:

- A sandbox that cannot be set up stops the launch. It never starts without one.
- Before any code of the game runs, the helper library checks that a file which must
  be refused is refused, and stops Java otherwise.

## Windows

`src-tauri/src/sandbox/windows.rs` starts Java in an
[AppContainer](https://learn.microsoft.com/windows/win32/secauthz/appcontainer-isolation).
It needs no administrator rights. Each instance has a container of its own, and the
folders above are opened to it by their permissions. All of its programs are in a job,
so none of them outlives the game or the launcher.

- **Links:** a game could leave a link in its folder which the launcher, which is not
  sandboxed, would follow. `links.rs` notes the links before a launch, and removes
  those that are new after it, or before the next work on the instance.
- **Helper library:** `src-sandbox-agent` is loaded into Java. Java asks for folders
  above its own and for the root of the drive, which are refused, and gives up. The
  library answers such questions itself. It is there for compatibility and is no part
  of the boundary.
- **Strict and Custom:** the container gets no network at all. The helper library sends
  Java's connections through a pipe to the launcher (`relay.rs`), which resolves the
  name and decides. A mod that goes around the library reaches nothing. As many sites
  can share an address, the relay also reads the site's name in what is sent first, in
  TLS, HTTP or, with Custom, the packet that joins a Minecraft server. Other ports of
  the address can belong to someone else, so they are refused. It cannot see into TLS,
  where a mod could still ask for another site of the same CDN. CDNs commonly turn that
  down. All other protocols are refused, except to an address that the user entered.
- **Handle checks:** containers end a program that uses an invalid handle. NVIDIA's
  OpenGL driver does, so this check is switched off, as it is for any normal program.

Only Windows 11 has been tried. Where the container cannot be made, the switch cannot
be turned on, and an instance that has it on from another computer does not start.

## Linux and macOS (planned)

The launcher does not run there yet. The two do not share a sandbox, although both
are Unix: each has one of its own in the system.

| | Boundary | Open point |
|---|---|---|
| Linux | [bubblewrap](https://github.com/containers/bubblewrap): a new view of the files with only the folders above in it | Ubuntu 24.04 restricts user namespaces, so it needs an AppArmor profile, installed with the package |
| macOS | `sandbox-exec` with a profile that lists the folders above | Apple calls it deprecated, and offers no other way for a program such as Java |

What can be shared is all above the boundary: the settings, the rules for domains, the
relay, the check of links, and the rule never to start without. On both, Strict and
Custom would give the game no network but a socket to the relay. `Container` in
`windows.rs` is what each system has to provide, `unsupported.rs` is its empty form.
