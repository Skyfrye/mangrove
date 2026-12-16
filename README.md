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

1. Download the newest `mangrove-buildNN.zip` (build 53 now) from [Releases](https://github.com/Skyfrye/mangrove/releases).
2. Right-click the zip, choose **Extract All**, and open the extracted `mangrove` folder. Don't start it from
   inside the zip.
3. Double-click `mangrove.exe`. The launcher opens; it finds the game's folder on your drives, or asks you to
   pick it.
4. Under **Console** choose **Xbox Series X** (more detail, 10 GB+ cards) or **Xbox Series S** (8 GB cards),
   then press **PLAY**. `series-x.cmd` and `series-s.cmd` start one or the other directly.
5. At the first start, **Download them now** fetches DLSS, DLSS frame generation and FSR (about 200 MB). On NVIDIA cards Windows
   asks once for administrator rights for one driver setting; saying no still plays.
6. The first start compiles the shaders the game needs behind the loading screen. The rest are made while you play,
   so the first sessions after an install or an update stutter more. **COMPILE** on the launcher's Library page makes
   them all beforehand.

In the game, **F10** opens Mangrove's settings (picture, upscaler, frame rate, keys), **F5** the Protagonist
Swap, **V** first person and **Home** the GPS menu. Keys can be changed in the launcher: **Settings > Edit Controls**. Saves are kept in `%LOCALAPPDATA%\mangrove\data`. With a problem, send
`<game folder>\mangrove-logs\play.log`.

## Why Mangrove

Many forks share this base, and good ones; a lot of what is here came from them, with credit. What we put first:

- **Numbers you can check.** The frame rates below are counted without generated frames, with the render size and
  the console mode next to them (and the slowest 1% for build 53), and our bad results are in the table too. A big number from Series S
  at a low render size with frame generation is not the same as native Series X.
- **The Series X picture at native resolution.** The speed work goes into making the same picture in less time: in
  builds 52 and 53 our street view got 2 to 2.5 ms a frame faster at native 1440p with ray tracing on. Choices that
  cost picture quality (Light mode, the low settings) are there, but they are yours to switch on.
- **One program, few decisions.** `mangrove.exe` is the launcher and the game layer for both consoles. It reads the
  card and memory and suggests the console and settings; **BEST PERFORMANCE** goes back to them in one press.
- **Changes you can switch off.** The newer speed and stability changes sit behind one **Test fixes** switch, so a
  wrong picture can be traced to one of them without going back a build. Each release says what was tested and what
  was not.
- **Fixes from everywhere.** We read what the other forks change and bring the fixes over by hand, about 60 from
  larpcity alone in builds 35 to 48 and sixteen more from three forks in builds 52 and 53.
- **A lot built in.** Speedometer, GPS, first person, Protagonist Swap, vehicle camera views, ultrawide, a benchmark,
  a mods page and full key rebinding, without hunting for separate downloads.

**What we do not claim.** We have not benchmarked the other forks against Mangrove on the same PC and route, so we do
not say it is the fastest. Our own testing is on one NVIDIA card (RTX 5080). For Linux, look at
[vodka](https://github.com/skuza-oss/vodka), which supports it (experimentally); we don't. Radeon support here is
ported from vodka-rdna and larp-amd, and we have no Radeon card to test it on.

## Frame rate: what to expect

**Frame time** is the average time per frame (lower is better) and **fps** the same as a rate. Generated frames are
never counted.

### Build 53 on our PC

RTX 5080 16 GB, Ryzen 7 9800X3D, 32 GB. Series X, native 2560x1440, ray tracing on, no upscaler to a higher size, no
frame generation. Standing camera, 10 seconds a view. The slowest 1% is the frame time that 1 frame in 100 exceeds.

| View | Build 52 | Build 53 | fps, build 53 | Slowest 1%, build 53 |
|---|---|---|---|---|
| Street, night | 22.4-22.9 ms | 21.3-21.7 ms | 46-47 | 22.6-24.9 ms |
| Street, noon | 20.0 ms | 19.4 ms | 51 | 20.3 ms |
| Water, night | 18.5-19.0 ms | 17.6-17.7 ms | 57 | 18.8-19.6 ms |
| Water, noon | 17.6 ms | 16.9 ms | 59 | 17.5 ms |

Measured on 16 December 2026, one commit before the published program, which only adds a setting for the overlay's key
and was not started in the game itself. Night rows are two starts of build 52 and three of build 53, noon rows one of
each. These are fixed views, not play: expect lower numbers in heavy traffic, and see the sessions below.

### Real sessions, older builds

From the `mangrove-logs\play.log` of our and testers' sessions, counted only once the game world is up. No tester has
sent a build 52 or 53 log yet.

| Graphics card | Build | Console, output from render size | Frame gen | Frame time | fps | Session |
|---|---|---|---|---|---|---|
| RTX 5080 16 GB | 34 | Series X, 1440p from 1488x832 | 3x | 23.8 ms | 42 | 48 min of play |
| RTX 5080 16 GB | 35 | Series X, native 1440p | off | 22.8-25.4 ms | 39-44 | five 4-min walks |
| RTX 5080 16 GB | 35 | Series S, 1440p from 1712x960, Ray Reconstruction | 3x | 23.0-25.0 ms | 40-43 | three 4-min walks |
| RTX 4070 Ti 12 GB | 46 | Series X, native 1080p | 2x | 30.8 ms | 32 | 23 min of play |
| RTX 4070 Ti 12 GB | 27 | Series S, 1080p from 1120x624 | 2x | 31.1 ms | 32 | 5 min of play |
| RTX 4070 SUPER 12 GB, PCIe running at x1 | 42 | Series X, native 1440p | 2x | 77.5 ms | 13 | 60 min of play |
| the same PC | 42 | Series X, 1440p from 1280x720, low settings | 2x | 57.2 ms | 17 | 165 min of play |
| RTX 3070 Laptop 8 GB | 46 | Series S, 1080p from 960x544 | off | 24.8-27.7 ms | 36-40 | two plays, 2 min together |
| RTX 5050 Laptop 8 GB (Core i7-14650HX) | 46 | Series S, 1080p from 960x544 | off | 26.3 ms | 38 | 5 min of play |
| RTX 5050 Laptop 8 GB | 46 | Series S, 1080p from 960x544 | 3x | 32.8 ms | 30 | 107 min of play |
| RTX 5050 Laptop 8 GB | 33 | Series S, 1080p from 640x368 | off | 31.6-33.3 ms | 30-32 | three 20-30 min plays |

With frame generation the screen shows 2 to 3 times the fps given here. The 4070 SUPER's card was connected with one
PCIe lane instead of sixteen, which is our best guess for its result: if your fps is far below this table, check that
first (GPU-Z shows it). 8 GB cards are the weak spot, with the deepest frame drops: use Series S, and try Light mode
(F10, Picture page). Send your `play.log` with your card and processor and we add your numbers.

## What is in it

- **Launcher** (ported from Ignition): game folder, console, upscaler downloads, mods, saves, settings, key rebinding,
  a build chooser, play time, shader compiling and a **BENCHMARK** row that runs VIrage, a separate tool.
- **Picture**: DLSS and FSR, frame generation (with a dynamic target on RTX 50 cards), DLSS Ray Reconstruction as a
  Series S, Reflex, 21:9 and 32:9 screens (off by default; not yet seen on a real ultrawide screen).
- **Driving**: a speedometer with its own gauge for cars, motorcycles, boats and aircraft (km/h, mph or off), the game's
  own vehicle camera views on **V** (off by default), and x3GPS for more sensible routes.
- **Keyboard and mouse**: separate bindings on foot, aiming, in vehicles, in aircraft and in menus, and key pictures in
  the game that follow your own keys. Controllers work too.
- **First person** (**V**), using the game's own view, and the **Protagonist Swap** mod (**F5**).
- **Mods**: the launcher's Mods page lists community mods and installs some of them; `.dll` and `.asi` mods go in the
  `mods` folder, each with an on/off switch. They are other people's code and we have not reviewed them.
- **Stability**: fixes for multi-second stalls, memory growth, a collapse after changing graphics settings, a crash at
  the start of the game, and a long list of card and memory guards.
- Saves in `%LOCALAPPDATA%\mangrove\data`, carried over from earlier builds.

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
- **[vodka-evail](https://github.com/evaildev/vodka-evail)** by evaildev (GPL-3.0-or-later): the speedometer's gauges,
  its vehicle list (from **CptnTrainer** by CptnMathh, GPL-3.0-or-later) and the places it reads gear and revs from.
- **[x3GPS](https://github.com/Alexr03/x3GPS)** by Alexr03 (MIT): comes with the download in `mods\x3gps`, built from its
  0.2.0 source.
- **clancy-larp** by ka1qux and **funk-larp** by funkyraptorzz (GPL-3.0): guards in builds 52 and 53 for the card,
  the watchdog and ray tracing.
- **[larp-more-better](https://github.com/larp-more-better/larp-more-better)** by its contributors (GPL-3.0-or-later):
  ray-tracing, memory and texture guards, the processor check, audio timing and the spill trim. It credits the rule
  behind the protection of kept textures to the AMER project.
- **[Project Kovak](https://github.com/wagnur/Project-Kovak)** by wagnur and its contributors (GPL-3.0-or-later): the
  Heat haze option, which came from **Darner** by TrustNo1 (GPL-3.0) and before that from **VIda**.
- **[DropItLikeItsHot](https://github.com/RicerBoy/DropItLikeItsHot)** by RicerBoy and its contributors
  (GPL-3.0-or-later): the read-back upload snapshot and the pipeline chunks.
- **[zeldapkmn/larp](https://github.com/zeldapkmn/larp)** by zeldapkmn and its contributors (GPL-3.0-or-later): the sun
  shadows' leaf test and the lamp shadow filters (both off by default).
- **victory-rx580** by bymsec: the idea of running mesh programs as vertex programs.
- **[VI-Ultrawide](https://github.com/outcome/VI-Ultrawide)** by outcome (MIT): the ultrawide patch lists.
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

The source in this repository is that of **build 53**.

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
