# mangrove

A fork of larp (CNF's modified [VIctory](https://github.com/Marvisak/VIctory)) that runs an Xbox Series title
natively on Windows from files you supply.

This repository contains no game files, code or assets. You need your own copy of the game (the folder that has
`game_scarlett_master.exe`). Not affiliated with or endorsed by the game's developer or publisher. The replacement
shaders larp keeps in `shaders/replace/` are left out; the layer builds and runs without them.

## How to run

Windows 10 or 11 (64-bit), a graphics card with 8 GB or more.

1. Download the newest `mangrove-buildNN.zip` (build 58) from [Releases](https://github.com/Skyfrye/mangrove/releases).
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

Frame time is the average per frame (lower is better). Generated frames are never counted.

### Build 57, our PC

RTX 5080 16 GB, Ryzen 7 9800X3D, 32 GB. Native 2560x1440, ray tracing on, no frame generation. Night, fixed camera,
10 seconds a view; the drive is one scripted route by car, bike, boat and on foot. Slowest 1% is the frame time that
1 frame in 100 exceeds.

| View | Console | Build 55 | Build 57 | fps, build 57 | Slowest 1%, build 57 |
|---|---|---|---|---|---|
| Street, night | Series X | 20.3 ms | 20.3 ms | 49 | 23.1 ms |
| Water, night | Series X | 17.2 ms | 16.2 ms | 62 | 19.0 ms |
| Street, night | Series S | 17.1 ms | 14.9 ms | 67 | 19.1 ms |
| Water, night | Series S | 13.8 ms | 13.0 ms | 77 | 16.3 ms |
| Drive | Series X | - | 19.9-21.5 ms | 47-50 | 22.4-31.7 ms |

Measured 17 December 2026 with build 56; build 57 differs from it only in the overlay. A second PC with the same card
and an 8-thread processor gives the same: street 19.9 ms (50 fps), water 16.2 ms (62 fps), drive 19.8-20.8 ms. Fixed
views, not play: expect lower numbers in heavy traffic. These views are not comparable with the build 53 table this
README had before (its camera pointed elsewhere).

### Real sessions

From testers' `mangrove-logs\play.log`, counted once the game world is up, newest first.

| Graphics card | Processor | Build | Console, render size | Frame gen | Frame time | fps | Session |
|---|---|---|---|---|---|---|---|
| RTX 5050 Laptop 8 GB | i7-14650HX | 54 | Series S, 1080p from 960x544, Light mode | off | 31.0 ms | 32 | 15 min |
| RTX 4070 Ti 12 GB | i7-14700K | 53 | Series X, native 1080p | 2x | 25.5 ms | 39 | 83 min |
| RTX 4070 Ti 12 GB | i7-14700K | 52 | Series X, native 1080p | 2x | 26.8 ms | 37 | 27 min |
| RTX 5080 16 GB | Ryzen 9 9950X3D | 49 | Series X, native 1440p | 2x | 26.6 ms | 38 | 131 min |
| RTX 3070 Laptop 8 GB | | 46 | Series S, 1080p from 960x544 | off | 24.8-27.7 ms | 36-40 | 2 min |
| RTX 5050 Laptop 8 GB | | 46 | Series S, 1080p from 960x544 | 3x | 32.8 ms | 30 | 107 min |
| RTX 4070 SUPER 12 GB, PCIe x1 | | 42 | Series X, native 1440p | 2x | 77.5 ms | 13 | 60 min |
| same PC | | 42 | Series X, 1440p from 1280x720, low | 2x | 57.2 ms | 17 | 165 min |

With frame generation the screen shows 2 to 3 times these fps. The 5050 (build 54) and 5080 (build 49) sessions had
tens of thousands of shaders still compiling at the end, so they include first-play stutter; **COMPILE** on the
Library page avoids that. The 4070 SUPER ran with one PCIe lane instead of sixteen, our best guess for its result; check that first if your fps is
far below. 8 GB cards have the deepest drops: use Series S and try Light mode (F10, Picture page). Send your `play.log`
with your card and processor and we add it.

## What is in it

- **Launcher** (ported from Ignition): game folder, console, upscaler downloads, mods, saves, settings, key rebinding,
  build chooser, shader compile, and a BENCHMARK row that runs VIrage.
- **Picture**: DLSS, FSR, frame generation, DLSS Ray Reconstruction (Series S), Reflex, 21:9 and 32:9 (off by default).
- **Driving**: speedometer, the game's vehicle camera views on **V** (off by default), x3GPS routes.
- **Controls**: separate keyboard and mouse bindings on foot, aiming, vehicles, aircraft and menus. Controllers work.
- **First person** (**V**) and **Protagonist Swap** (**F5**).
- **Mods**: the Mods page lists and installs some community mods; `.dll` and `.asi` files go in `mods`, each with an
  on/off switch. They are other people's code and we have not reviewed them.
- **Stability** fixes for stalls, memory growth, settings-change collapses and a start-up crash.

Changes newer than the last release sit behind one **Test fixes** switch. Each release says what was and wasn't tested.

Tested on one NVIDIA card (RTX 5080). Radeon support is ported from vodka-rdna and larp-amd, untested here.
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

Source is that of **build 58**. Needs Windows 10/11 x64, Rust (pinned in `rust-toolchain.toml`), a C++17 compiler and `dxc`.

```powershell
cargo build --release -p larp
target\release\larp.exe
```

Release builds rename `larp.exe` to `mangrove.exe`.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
