# mangrove

A fork of larp (CNF's modified [VIctory](https://github.com/Marvisak/VIctory)) that runs an Xbox Series title
natively on Windows from files you supply.

This repository contains no game files, code or assets. You need your own copy of the game (the folder that has
`game_scarlett_master.exe`). Not affiliated with or endorsed by the game's developer or publisher. The sources of the
replacement shaders (`shaders/replace/`) are left out. The release zips carry them compiled; a build from this source
runs without them, so it lacks the speed gains and picture fixes they give.

## How to run

Windows 10 or 11 (64-bit), a graphics card with 8 GB or more.

1. Download the newest `mangrove-buildNN.zip` (build 69) from [Releases](https://github.com/Skyfrye/mangrove/releases).
2. Right-click the zip, **Extract All**, and open the `mangrove` folder. Don't run it from inside the zip.
3. Double-click `mangrove.exe`. It finds the game folder, or asks you to pick it.
4. Under **Console** choose **Xbox Series X** (10 GB+ cards) or **Xbox Series S** (8 GB cards), then **PLAY**.
   `series-x.cmd` and `series-s.cmd` start one or the other directly.
5. At the first start, **Download them now** fetches DLSS, DLSS frame generation and FSR (about 200 MB). On NVIDIA
   cards Windows asks once for administrator rights for one driver setting; saying no still plays.
6. Shaders compile behind the loading screen; the rest are made while you play, so the first sessions after an
   install or update stutter more. **COMPILE** on the Library page makes them all beforehand.

In game: **F10** settings, **F5** Protagonist Swap, **V** first person, **Home** GPS. Keys change in the launcher under
**Settings > Edit Controls**. Saves are in `%LOCALAPPDATA%\mangrove\data`. For a problem, send
`<game folder>\mangrove-logs\play.log`.

## Frame rate

Frame time is the average per frame (lower is better). Only the column marked frame generation counts generated
frames.

**These tables are from builds 56 to 61 (17 to 19 December 2026), with depth of field off, the default then. They are
not build 69 numbers;** the release notes say what later builds changed.

### Build 60, our PC

RTX 5080 16 GB, Ryzen 7 9800X3D, 32 GB. Native 2560x1440 (DLSS at full size, no Ray Reconstruction), ray tracing on,
no frame generation. Night, fixed camera; the same views as measured for build 57. Slowest 1% is the frame time that
1 frame in 100 exceeds.

| View | Console | Build 57 | Build 60 | fps, build 60 | Slowest 1%, build 60 |
|---|---|---|---|---|---|
| Street, night | Series X | 20.3 ms | 20.5 ms | 49 | 22.9 ms |
| Water, night | Series X | 16.2 ms | 16.8 ms | 60 | 17.7 ms |

Measured 19 December 2026, second of two runs (the first warms shaders). Builds 58 to 60 fixed stutter, sound and
crashes, not the frame rate: the same views give the same numbers within run-to-run noise (about 0.5 ms). Series S
and the drive were not measured again.

### VIrage benchmark, our PC

[VIrage](https://github.com/VIrage-bench/VIrage) 0.7.0, every zone in one launch: its six reference zones, Emerald
Spring and the 10-minute Atlantic day/night route. Build 61 candidate, measured before build 61 was released.
Series X, native 2560x1440, DLSS Ray Reconstruction, sharpening 0.3, no frame generation, no frame cap. These are
the game's own frames.

| Zone | fps | Median | Slowest 5% | Slowest 1% | VIrage fps, frame generation 2x |
|---|---|---|---|---|---|
| Abismo Key road | 49.0 | 20.5 ms | 23.1 ms | 24.2 ms | 88.5 |
| Vice City downtown | 42.7 | 23.3 ms | 26.6 ms | 29.2 ms | 77.4 |
| Atlantic coast | 41.5 | 24.0 ms | 27.4 ms | 28.9 ms | 76.7 |
| Port Gellhorn road | 45.0 | 22.1 ms | 24.7 ms | 26.0 ms | 81.5 |
| Emerald Spring | 41.6 | 24.2 ms | 27.5 ms | 28.3 ms | 76.5 |
| Jason's house | 45.2 | 21.9 ms | 24.9 ms | 28.0 ms | 81.7 |
| Atlantic, day (300 s) | 42.5 | 23.4 ms | 26.6 ms | 28.4 ms | 77.8 |
| Atlantic, night (300 s) | 41.6 | 23.9 ms | 26.8 ms | 28.4 ms | 76.8 |
| Fast drive, 180 km/h | 41.3 | 23.8 ms | 29.4 ms | 36.0 ms | 75.9 |

Measured 19 December 2026. All nine zones finished; the card is the limit everywhere (21-26 ms of its time a frame).
VIrage flagged background load in four zones (a compile ran beside it), so those may read slightly low.

The last column is VIrage's own count (frames reaching the screen) with DLSS frame generation 2x and a 60 fps game
cap, the way we play: mean of the nine zones 79.2, slowest 1% 13-20 ms. Build 61 stops the game's needless upscaler
resets inside interiors, which had cut the generated frames there: Jason's house went from 66 to 81-82, and its
floor reflections no longer crawl.

Two traps if you run VIrage yourself. It starts a fresh game profile, which has the console's own 30 fps cap: set
`frame_rate = 60` (or higher) in `settings.ini`, or every zone reads 30 (60 with frame generation). And its fps
counts what reaches the screen, so with frame generation on it counts generated frames too.

### Real sessions

From testers' `mangrove-logs\play.log` (its summary line), counted once the game world is up, newest first.

| Graphics card | Processor | Build | Console, render size | Frame gen | Frame time | fps | Session |
|---|---|---|---|---|---|---|---|
| RTX 4070 Ti 12 GB | i7-14700K | 60 | Series X, 1080p from 1280x720 | off | 18.6 ms | 54 | 109 min |
| RTX 4070 Ti 12 GB | i7-14700K | 59 | Series X, 1080p from 1280x720 | off | 17.5 ms | 57 | 14 min |
| RTX 5080 16 GB | Ryzen 9 9950X3D | 59 | Series X, 1440p from 1707x960, Ray Reconstruction | 2x | 19.2 ms | 52 | 32 min |
| RTX 4070 SUPER 12 GB | i5-14400F | 58 | Series X, 1440p from 1485x835 | 2x | 19.6 ms | 51 | 125 min |
| same PC, earlier session | | 58 | same | 2x | 24.9 ms | 40 | 53 min |
| RTX 5050 Laptop 8 GB | i7-14650HX | 58 | Series S, 1080p from 960x544, Light mode | off | 25.1 ms | 40 | 39 min |
| RTX 3070 Laptop 8 GB | i7-12700H | 57 | Series S, 1080p from 960x544, Light mode | off | 30.7 ms | 33 | 17 min |
| RTX 4070 SUPER 12 GB | i5-14400F | 57 | Series X, 1440p from 1280x720 | 2x | 38.8 ms | 26 | 86 min |
| RTX 4070 Ti 12 GB | i7-14700K | 56 | Series X, 1080p from 1280x720 | off | 19.4 ms | 52 | 74 min |
| RTX 5050 Laptop 8 GB | i7-14650HX | 56 | Series S, 1080p from 960x544 | off | 26.3 ms | 38 | 42 min |

With frame generation the screen shows about twice these fps. All these sessions had every shader compiled by the
end. Testers changed their settings between sessions, so rows of the same PC are not a clean before and after.
8 GB cards have the deepest drops: use Series S and try Light mode (F10, Picture page). Send your `play.log` with
your card and processor and we add it.

## What is in it

- **Launcher** (ported from Ignition): game folder, console, upscaler downloads, mods, saves, settings, key rebinding,
  build chooser, shader compile, and a BENCHMARK row that runs VIrage (version 0.3.0).
- **Picture**: DLSS, FSR, frame generation, DLSS Ray Reconstruction (RTX cards, off by default), Reflex, 21:9 and
  32:9 (off by default).
- **Driving**: speedometer, the game's vehicle camera views on **V** (off by default), x3GPS routes.
- **Controls**: separate keyboard and mouse bindings on foot, aiming, vehicles, aircraft and menus. Controllers work.
- **First person** (**V**) and **Protagonist Swap** (**F5**).
- **Mods**: the Mods page lists and installs some community mods; `.dll` and `.asi` files go in `mods`, each with an
  on/off switch. They are other people's code and we have not reviewed them.
- **Stability** fixes for stalls, memory growth, settings-change collapses and a start-up crash.

Fixes still waiting for testers sit behind one **Test fixes** setting, which is on by default in these releases. Turn
it off if something looks wrong. Each release says what was and wasn't tested.

We test on RTX 5080 cards only; testers report from other NVIDIA cards. Radeon support is ported from vodka-rdna and
larp-amd, untested here.
For Linux, see [vodka](https://github.com/skuza-oss/vodka).

## Credits

- [VIctory](https://github.com/Marvisak/VIctory) by Marvisak and contributors, via larp by CNF (its source releases): the base (GPL-3.0-or-later).
- [larp](https://github.com/larpcity/larp) by larpcity and contributors (GPL-3.0): many fixes ported.
- GIMZZY larp 2.0.0 (GPL-3.0-or-later, section 7(b) attribution kept): allocator, descriptor leak, sun shadow floor, driving camera, seat reading.
- [vodka](https://github.com/skuza-oss/vodka) by skuza-oss and contributors (GPL-3.0): replacement shaders, ray-tracing structure, XMA, HDR, borderless, Radeon support; [mimalloc](https://github.com/microsoft/mimalloc) (MIT) as allocator.
- [Darner](https://git.gtahub.st/TrustNo1/Darner) by TrustNo1 (GPL-3.0): mouse and keyboard support.
- [Ignition](https://github.com/zro-zro-zro-zro/Ignition) by zro (MIT): the launcher, ported to Rust. Key art is fetched at run time, not kept here.
- [Launcher do Rafa](https://github.com/RParagon/Launcher-do-rafa) by RParagon (MIT): launcher window design. No images or fonts included.
- [Kerosene](https://github.com/ACDevkit/Kerosene) by ACDevkit (MIT) and [first-person-native](https://github.com/ChuangHoward902/first-person-native) by ChuangHoward902 (MIT): first person and the money menu. Kerosene credits KillianG/gta6-mod-sdk and VISE (MIT).
- GTA VI NativeDB (ScriptHook VI, [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)): script native names. El1xr's VIctory fork notes (GPL-3.0): how natives are called.
- [protagonist-swap-mod](https://github.com/Sweet-Victory/protagonist-swap-mod) by Sweet-Victory (GPL-3.0-or-later).
- [Menyoo DX12](https://github.com/joeplenty/menyoo-dx12) by joeplenty (MIT): its plugin SDK is vendored; the launcher downloads Menyoo on request.
- [iconicpink-blue](https://github.com/neverresetbr/iconicpink-blue) by neverresetbr: PC key icon design. Icons are made on your PC; none are shipped.
- [x3GPS](https://github.com/Alexr03/x3GPS) by Alexr03 (MIT).
- [vodka-evail](https://github.com/evaildev/vodka-evail) by evaildev (GPL-3.0-or-later) and CptnTrainer's vehicle list (GPL-3.0-or-later): speedometer.
- [larp-more-better](https://github.com/larp-more-better/larp-more-better) (GPL-3.0-or-later), [Project Kovak](https://github.com/wagnur/Project-Kovak) (GPL-3.0-or-later), [DropItLikeItsHot](https://github.com/RicerBoy/DropItLikeItsHot) (GPL-3.0-or-later), [zeldapkmn/larp](https://github.com/zeldapkmn/larp) (GPL-3.0-or-later), [MiniXS](https://github.com/Androtim/MiniXS) (GPL-3.0-or-later), [luna-emu](https://github.com/immutex/luna-emu) (GPL-3.0), [SamHDQ/larp](https://github.com/SamHDQ/larp) (GPL-3.0), [larp-slopsoup](https://github.com/joojoooo/larp-slopsoup), gamingwithhomie, AMER and VIda: guards, fixes and ports.
- [larp](https://github.com/rickestrickster/larp) by rickestrickster (GPL): DLSS Ray Reconstruction input.
- clancy-larp by ka1qux and funk-larp by funkyraptorzz (GPL-3.0): card and watchdog guards.
- [VI-Ultrawide](https://github.com/outcome/VI-Ultrawide) by outcome (MIT): ultrawide patch lists.
- [XCL](https://github.com/ivall/xcl) by ivall (GPL-2.0-only): reference only; fixes written anew.
- victory-rx580 by bymsec: mesh programs as vertex programs.

## Building

Source is that of **build 69**. Needs Windows 10/11 x64, Rust (pinned in `rust-toolchain.toml`), a C++17 compiler and `dxc`.

```powershell
cargo build --release -p larp
target\release\larp.exe
```

Release builds rename `larp.exe` to `mangrove.exe`.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
