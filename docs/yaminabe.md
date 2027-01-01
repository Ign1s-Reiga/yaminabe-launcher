# Yaminabe

Two or more players make one modpack out of random mods.

1. All players press "Create New Instance" in the library and choose Yaminabe.
2. One player opens a room and sends the invite code to the others, who join with it.
   Each player sets how many random mods they throw in.
3. The host starts. The host's launcher draws the mods, and all launchers install them.

## How players connect

The others connect to the host's computer directly. No server is in between.

- **Same network:** the invite code works as it is. Windows may ask the host once whether
  `yaminabe-launcher` may use the network. That is the launcher, and the others can only
  join if the host allows it.
- **Elsewhere, with a VPN such as Tailscale:** replace the address before the colon with
  the host's address in the VPN.
- **Elsewhere, without one:** the host's router has to forward TCP port 25599 to the host's
  computer. Replace the address before the colon with the host's public address.

The room takes another port if 25599 is in use. The number after the colon is the one.
The connection is not encrypted. It carries the players' names, the room's settings and
the IDs of the mods, no account data.

## What is drawn

- Mods for the room's Minecraft version and mod loader that pass its filters. A mod's kinds
  are the ones that its site shows for it.
- What a mod needs comes along, also if a filter for kinds or downloads leaves it out. A mod
  that needs one that is left out by name is not drawn.
- Only releases and betas that every launcher can download.
- CurseForge counts only if every player has a CurseForge API key in Settings. CurseForge
  lists no more than its 10,000 most downloaded mods.

A mod is not drawn next to one that its site says it conflicts with. Random mods can still
break each other: open the instance's Mods tab and switch off what the game names.

## Safety

A guest's launcher gets only the IDs of mods from the host. It looks up each file at
CurseForge or Modrinth itself. Random mods are still programs by strangers, so think about
running the instance in the [sandbox](sandbox.md).
