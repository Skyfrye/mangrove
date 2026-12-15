# ui_logic: Ignition's non-UI logic in Rust, for Mangrove

A file-by-file port of the non-UI part of Ignition (C#, MIT, (c) 2026 zro, commit ed653a59: the
design and the logic). One Rust file per C# file, same names in snake_case. Nothing here draws or
opens a window; the pages in `play::launcher::pages` call it. Where Mangrove already had a hardened
layer (`launcher::ini`, `launcher::saves`, `launcher::zip`, `launcher::items`, `builds`, `history`,
`autoset`, `pcscan`, `larp_pc_icons::bindings`) the module wraps it instead of copying it.

Start from `Package` (mod.rs): `Package::new()` reads the real install, `Package::with(root,
game_dir, data)` is for tests. It gives `options_ini()`, `bindings_ini()`, `settings_ini()`,
`saves_dir()`, `backups_dir()`, `logs_dir()`, `log_file()`, `run_dir()`, `cache_dir()`.

Where things live: options.ini and bindings.ini in the package root; data in
`%LOCALAPPDATA%\mangrove\data\<title id>`; logs in `<game>\mangrove-logs` (`play.log`,
`play-prev.log`, `launcher.log`, `crashes.log`); the run folder `<game>\mangrove-run`; the build
library `%LOCALAPPDATA%\mangrove\builds`.

## File map (C# -> Rust)

| C# | Rust | Notes |
|---|---|---|
| LarpSettings.cs | larp_settings.rs | same API over options.ini, settings.ini, switches; `NAMED` options with one-line text and `detect` (per-PC recommendation from autoset) |
| Hardware.cs | hardware.rs | `pcscan` cards, feature support, GPU preference (HKCU) |
| Saves.cs | saves.rs | wraps `launcher::saves`; headers, rename, export, backup, delete to Recycle Bin, import/restore with safety backup and zip-slip checks |
| Carry.cs | carry.rs | earlier installs list; `over` merges options.ini/bindings.ini keys the new install lacks |
| Accounts.cs | accounts.rs | `accounts\<id>`; current in `%LOCALAPPDATA%\mangrove\account.txt`; delete moves to `backups\accounts` |
| GitHub.cs | github.rs | releases only from `Skyfrye/mangrove`, https, URL pinned, cache + ETag, curl with `--proto =https` |
| Setup.cs | setup.rs | the build chooser's library: download then unpack into `builds`, never into the game folder |
| ForkLaunch.cs | fork_launch.rs | `builds::hand_off` starts the chosen build |
| ExeIdentity.cs | exe_identity.rs | the build stamp; never writes into a program |
| ProcessList.cs | process_list.rs | exe path, start time, started-since |
| Updater.cs | updater.rs | offers a newer build after a click; no self-replacement |
| Mods.cs, Vise.cs, mods.json | mods.rs, vise.rs, mods.json | catalog + switches for the 3 built-in mods and Menyoo DX12 once installed; external mods carry `in_mangrove:false` and a reason |
| (new) | menyoo.rs | Menyoo DX12 (joeplenty): latest official release downloaded on the player's click, unpacked into `mangrove-run` (mods-folder and trainer mode), listed for an exact REMOVE; the Story characters plugin copied into `menyooStuff\plugins` |
| ReShade.cs | reshade.rs | off by default, into `mangrove-run`; UNTESTED with the D3D12 layer |
| DiscordPresence.cs | discord_presence.rs | off by default; needs the player's own application id |
| CrashHelp.cs | crash_help.rs | crash-cause parse over `crashes.log`, `launcher.log` and the run's error line |
| Shell.cs | shell.rs | state of Chip, SegmentSwitch, SectionNav, brand name, log access |
| QuitHotkey.cs | quit_hotkey.rs | `Hotkey` parse/format, `Watch` (RegisterHotKey while the game is in front), `close_gently`, `hidden_cursor` |
| MouseLock.cs | mouse_lock.rs | `ClipCursor` follower |
| GameWindow.cs | game_window.rs | renames "Americas" to the game name, strips the fps suffix; icon/taskbar identity not ported (the exe carries them) |
| DilihKeymap.cs | dilih_keymap.rs | onto `bindings.ini` via `larp_pc_icons::bindings` (in-place line edits, atomic write, validated) |
| Extras.cs | extras.rs | sizes, cache, save backups (keep 10, 1 GiB cap), bug report text, shortcuts |
| (new) | build_metrics.rs | per-build numbers over `history.rs` for a Builds page |
| (new) | questionnaire.rs | the post-run questionnaire model and `survey` switch |

**Darner.cs and DarnerSettings.cs are NOT ported**: Darner is a different runtime.

## API for page agents (short)

- Settings: `larp_settings::{options, groups, find, read, write, named, detect, recommendation}`.
  The named options (Light mode, frame generation + `LARP_FG_GATE`, upscaler and render scale, DLSS
  Ray Reconstruction, Series X look, water reflection size, volumetrics, NVIDIA profile, PC key
  icons, first person, frame rate cap, money menu, questionnaire, build library) each have a
  one-line description and the recommendation for this PC.
- Builds: `fork_launch::{list, choose, start, running}`, `setup::{state, install_release,
  install_zip, set_library}`, `github::releases`, `updater::{check, install}`.
- Saves/accounts/carry: `saves::*`, `accounts::*`, `carry::*`.
- Mods: `mods::{list, set_enabled}`, `vise::set_enabled` (master switch), `reshade::*`,
  `menyoo::{latest, download, install_zip, remove, set_enabled, sync_plugin}`,
  `discord_presence::DiscordPresence`.
- Running game: `quit_hotkey::Watch`, `mouse_lock::MouseLock`, `game_window::Watch`,
  `quit_hotkey::hidden_cursor`.
- Help: `crash_help::last_cause`, `extras::bug_report`, `shell::tail`.
- Metrics and questionnaire: `build_metrics::{records, stats, rows, compare}`,
  `questionnaire::Questionnaire` (`submit` writes onto the session's history line).

Fallible calls return `Result<_, String>` with a sentence a page can show.

## What was dropped or changed, and why

- Per-app sound output routing (undocumented COM), the driver-age warning (pcscan has no driver
  date), the bitmap icon builder.
- External VISE/DLL mod download and injection, mission-thumbnail downloads, larp packages:
  not in Mangrove (marked in `mods.json`). The one exception is Menyoo DX12, installed from its
  own Mods tab on the player's click and loaded by the game itself (`crate::menyoo`).
- ForkLaunch's PowerShell script reading: Mangrove hands off a build, it does not run scripts.
- Accounts keep their current id in `account.txt`, not options.ini (every options.ini key needs a
  row in the Settings items table).
- Network: no HTTP client dependency; `curl.exe` and `tar.exe` from System32 with
  `--proto =https --proto-redir =https`.
- If `launcher/` is ever retired, `ini`, `saves` and `zip` should move into this folder.
