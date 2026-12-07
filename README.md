# mangrove

A fork of larp (CNF's modified [VIctory](https://github.com/Marvisak/VIctory)), a compatibility layer that runs an
Xbox Series title natively on Windows from files the user supplies.

**This repository contains no game files, code or assets.** You need your own copy of the game. It is not
affiliated with or endorsed by the game's developer or publisher. The replacement shaders larp keeps in
`shaders/replace/` are left out here (they are made from the title's own programs); the layer runs without them.

## What this fork adds

- One program for Series X and Series S, with a first-start launcher (game folder, console, upscaler downloads).
- Shaders compiled behind the game's loading screen; shader translation with less CPU; relaunches reuse the cache.
- Fixes: memory growth, multi-second stalls (memory made in 2 MiB pieces), a range allocator hang, blocky
  smoke and fire, halos in fog, a settings page that showed no text and crashed.
- Keyboard and mouse: a full PC layout with separate bindings on foot, aiming, in vehicles, in aircraft and in
  menus; a driving camera that re-centres; key pictures in the game that follow the player's own keys.
- F10 menu: picture and upscaler settings, and a **Keys** page to rebind every key and mouse button.
- First person: V switches to the game's own built-in first-person view and back.
- The Protagonist Swap mod built in (F5).
- Off-by-default switches for the game's hidden settings rows (`LARP_FIRST_PERSON_ROWS=1`, `LARP_HIDDEN_ROWS=1`).

## Credits

- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its contributors is the base of everything
  here, by way of **larp** by CNF (its source releases). Licensed GPL-3.0-or-later; so is this fork.
- **GIMZZY** (larp 2.0.0, GPL-3.0-or-later with a section 7(b) attribution term, kept here): the range
  allocator fix, the descriptor-copy leak fix, the ray-traced sun shadow floor, the driving camera re-centre and
  the vehicle seat reading.
- **[protagonist-swap-mod](https://github.com/Sweet-Victory/protagonist-swap-mod)** by Sweet-Victory
  (GPL-3.0-or-later), built in from its source as `crates/larp-protagonist-swap`, with the names it credits.
- **[Kerosene](https://github.com/ACDevkit/Kerosene)** by ACDevkit (MIT) and
  **[first-person-native](https://github.com/ChuangHoward902/first-person-native)** by ChuangHoward902 (MIT): the
  camera fields and the call behind first person.
- **[XCL](https://github.com/ivall/xcl)** by ivall and its contributors (GPL-2.0-only) was used as a reference for
  how the same title behaves under another layer. Fixes inspired by it were written anew.
- **[Darner](https://git.gtahub.st/TrustNo1/Darner)** by TrustNo1 and its contributors (GPL-3.0) is the source of
  the mouse and keyboard support: the bindings, the 1:1 look hook and the map and menu hooks.
- **[iconicpink-blue](https://github.com/neverresetbr/iconicpink-blue)** by neverresetbr (commit `2cee0d1`; no
  licence published, use accepted by the maintainer on 28 November 2026) is the design of the PC key icons. The
  icons are made on the player's PC from their own game files (`larp pc-icons`); none are in this repository.

## Building

Requirements: Windows 10/11 x64, Rust (pinned in `rust-toolchain.toml`), a C++17 compiler, and `dxc` (the one
`DXC` names, else the newest of the Windows Kits, else `dxc` on the path).

```powershell
cargo build --release -p larp
target\release\larp.exe
```

With no arguments the program is the launcher. `larp.exe run <game dir>\<the title's exe> --execute` starts the
game directly.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
