# mangrove

A fork of larp (CNF's modified [VIctory](https://github.com/Marvisak/VIctory)), a compatibility layer that runs an
Xbox Series title natively on Windows from files the user supplies.

**This repository contains no game files, code or assets.** You need your own copy of the game. It is not
affiliated with or endorsed by the game's developer or publisher. The replacement shaders larp keeps in
`shaders/replace/` are left out of this repository (they are made from the title's own programs); the layer
builds and runs without them.

## How to run

You need Windows 10 or 11 (64-bit), a graphics card with 8 GB or more, and your own copy of the game (the
folder that has `game_scarlett_master.exe`).

1. Download the newest `mangrove-buildNN.zip` (build 48 now) from [Releases](https://github.com/Skyfrye/mangrove/releases).
2. Right-click the zip, choose **Extract All**, and open the extracted `mangrove` folder. Don't start it from
   inside the zip.
3. Double-click `mangrove.exe`. The launcher opens; it finds the game's folder on your drives, or asks you to
   pick it.
4. Under **Console** choose **Xbox Series X** (more detail, 10 GB+ cards) or **Xbox Series S** (8 GB cards),
   then press **PLAY**. `series-x.cmd` and `series-s.cmd` start one or the other directly.
5. At the first start, **Download them now** fetches DLSS, DLSS frame generation and FSR (about 200 MB). On NVIDIA cards Windows
   asks once for administrator rights for one driver setting; saying no still plays.
6. The first start compiles the card's shaders behind the loading screen: 5-20 minutes. Later starts are fast.

In the game, **F10** opens Mangrove's settings (picture, upscaler, frame rate, keys), **F5** the Protagonist
Swap and **V** first person. Keys can be changed in the launcher: **Settings > Edit Controls**. Saves are kept in `%LOCALAPPDATA%\mangrove\data`. With a problem, send
`<game folder>\mangrove-logs\play.log`.

## Frame rate: what to expect

Taken from the `mangrove-logs\play.log` of real sessions, ours and testers', counted only once the game world
is up. **Frame time** is the average time the game takes per frame (lower is better) and **fps** the same as a
rate. **1% low** is the frame time of the slowest 1% of frames: the frame drops you feel. With DLSS frame
generation the screen shows 2 or 3 times as many frames (**shown fps**, about). Testers' processors are not in
their logs.

| Graphics card | Build | Console, output from render size | Frame gen | Frame time | fps | 1% low (frame drops) | Shown fps | Session |
|---|---|---|---|---|---|---|---|---|
| RTX 5080 16 GB (Ryzen 7 9800X3D) | 35 | Series S, 1440p from 1712x960, Ray Reconstruction | 3x | 23.0-25.0 ms | 40-43 | 31-34 ms (29-32 fps) | ~120-130 | three 4-min walks |
| RTX 5080 16 GB | 35 | Series X, 1440p from 1488x832 (DLSS balanced) | 3x | 21.5-22.7 ms | 44-47 | 30-31 ms (32-33 fps) | ~130-140 | three 4-min walks |
| RTX 5080 16 GB | 35 | Series X, native 1440p | off | 22.8-25.4 ms | 39-44 | 28-29 ms (35-36 fps) | 39-44 | five 4-min walks |
| RTX 5080 16 GB | 34 | Series X, 1440p from 1488x832 | 3x | 23.8 ms | 42 | 32 ms (31 fps) | ~125 | 48 min of play |
| RTX 4070 Ti 12 GB | 27 | Series S, 1080p from 1120x624 | 2x | 31.1 ms | 32 | 66 ms (15 fps) | ~64 | 5 min of play |
| RTX 5050 Laptop 8 GB | 33 | Series S, 1080p from 640x368 | off | 31.6-33.3 ms | 30-32 | 56-63 ms (16-18 fps) | 30-32 | three 20-30 min plays |
| RTX 5050 Laptop 8 GB | 28 | Series S, 1080p from 960x544 | 3x | 40.0 ms | 25 | 59 ms (17 fps) | ~75 | 24 min of play |

The walks are the same scripted walk through the opening area; play sessions include driving and settings
changes. 8 GB cards are the weak spot: the game fills the card and the frame drops are deep. Use Series S and
Light mode (F10, Picture page) there. Send your `play.log` with your card and processor and we add your numbers.

## What this fork adds

- One program for Series X and Series S, with a launcher ported from Ignition: game folder, console, upscaler
  downloads, mods, saves, settings, key rebinding with combinations, a build chooser and play time.
- Frame rate: card and submit work trimmed (constants read as root constant buffers, fewer state changes,
  lock-free memory tracking), a swap chain of three buffers, caps of 90 and 120, pacing at the game's tick
  for less input lag.
- Saves in `%LOCALAPPDATA%\mangrove\data`, carried over from earlier builds.
- Getting into cars: hold D to move the carjack or hotwire with the mouse while the camera holds.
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
- **[larp](https://github.com/rickestrickster/larp)** by rickestrickster (GPL): the DLSS Ray Reconstruction
  colour-before-transparency input (off by default) and keeping the title's reflection denoiser under it.
- **[Kerosene](https://github.com/ACDevkit/Kerosene)** by ACDevkit (MIT) and
  **[first-person-native](https://github.com/ChuangHoward902/first-person-native)** by ChuangHoward902 (MIT): the
  camera fields and the call behind first person; Kerosene's wallet (which credits KillianG/gta6-mod-sdk and VISE,
  MIT) is the F6 money menu.
- **[vodka](https://github.com/skuza-oss/vodka)** by skuza-oss and its contributors (GPL-3.0), another fork of
  the same base: 13 of its hand-written replacement shaders and its ray-tracing structure mark, its heap-pass and
  bind-path savings, the launcher's PC checks, and its fixes for XMA decoding, Windows 10 power throttling,
  pipelines kept at exit, the stream budget, borderless letterboxing, HDR, mods, touchpad and the passenger seat's
  mouse buttons, and its Radeon support (from vodka-rdna and larp-amd) (ported by hand, each
  commit names its source). Its choice of **[mimalloc](https://github.com/microsoft/mimalloc)** (Microsoft, MIT) as
  the allocator is taken too.
- **[larp](https://github.com/larpcity/larp)** by larpcity and its contributors (GPL-3.0): ballot fixes in the
  tiled shadow shaders (#5604), the fence wait safety net (#5602), write-lock balance (#5591), subresource range
  clamps (#5576, #5557) and unaligned pipeline stream bytecode (e221ce2a, by way of
  [joojoooo/larp-slopsoup](https://github.com/joojoooo/larp-slopsoup) 92b9daba). Builds 35 to 48 port about 60 more
  of its changes, among them the crash stack and title watchdog switches `LARP_STACKS_AT_KILL` (d46c566) and
  `LARP_TITLE_WATCHDOG=0` (59bffbb), the alias pool page count (#4585, by gamingwithhomie) and a dot-product
  lowering from the VIctory rdna1 fork (#5590).
- **[MiniXS](https://github.com/Androtim/MiniXS)** by Androtim (GPL-3.0-or-later): NaN and divide-by-zero guards
  in three replacement shaders (#637, #638), by way of larp-slopsoup d0aea01.
- **[larp](https://github.com/SamHDQ/larp)** by SamHDQ (GPL-3.0): discarded render targets in the shared alias
  pool cleared as the console leaves them (86ec149f).
- **[luna-emu](https://github.com/immutex/luna-emu)** by immutex (GPL-3.0): stale loose memory windows not served
  again (80b5cbe6).
- Bench mode (`LARP_BENCH`) and Light mode call the title's script natives the way Kerosene's SDK does (cell layout and native
  ids from **Kerosene**, MIT) with names from the **GTA VI NativeDB** (ScriptHook VI, CC BY 4.0, via Kerosene's
  natives.h); El1xr's VIctory fork notes (GPL-3.0) on the handler shape. None of their code is included.
- **[XCL](https://github.com/ivall/xcl)** by ivall and its contributors (GPL-2.0-only) was used as a reference for
  how the same title behaves under another layer. Fixes inspired by it were written anew.
- **[Darner](https://git.gtahub.st/TrustNo1/Darner)** by TrustNo1 and its contributors (GPL-3.0) is the source of
  the mouse and keyboard support: the bindings, the 1:1 look hook, the map and menu hooks and the passenger
  seat's mouse buttons.
- **[Ignition](https://github.com/zro-zro-zro-zro/Ignition)** by zro (MIT, (c) 2026 zro) is the launcher: ported
  to Rust file by file and renamed Mangrove. Its key art is fetched from its repository at run time, not kept
  here.
- **[Launcher do Rafa](https://github.com/RParagon/Launcher-do-rafa)** by RParagon (MIT, commit `1ec9ac0`) is the
  design of the launcher window. None of its images, logos or fonts are included
  (`licenses/LAUNCHER-DO-RAFA-MIT.txt`).
- **[Menyoo DX12](https://github.com/joeplenty/menyoo-dx12)** by joeplenty: its plugin SDK (MIT) is vendored in
  `third-party/menyoo-plugin-sdk` (commit `032049e`). Menyoo's closed-source core is not part of this repository;
  the launcher downloads the official release when the player asks for it.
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

Release builds rename `larp.exe` to `mangrove.exe`. With no arguments the program is the launcher. `larp.exe run <game dir>\<the title's exe> --execute` starts the
game directly.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
