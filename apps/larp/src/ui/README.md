# Mangrove launcher window (`ui/`)

A Rust port of the UI core of **Ignition** by zro (https://github.com/zro-zro-zro-zro/Ignition, commit
ed653a59c01d863e627ef95184df097d6614b536), renamed Mangrove. **Based on Ignition by zro (MIT), (c) 2026 zro.**
The licence text is `licenses/IGNITION-MIT.txt`; every ported file starts with
`// Ported from Ignition's <File>.cs, (c) 2026 zro, MIT License (licenses/IGNITION-MIT.txt).`
Keep that line in every file you port, and keep the credit in About. Ignition's own logo (`mark.png`,
`icon.ico`) is not used: `mark.rs` draws Mangrove's own mark. Art is never committed: it is read from
`%LOCALAPPDATA%\mangrove\art\` (`art.rs` fetches missing files in the background, https, that repo and
commit only, size-capped, decoded with WIC).

## C# to Rust
| C# | Rust |
|----|------|
| Native.cs, Program.cs (what applies) | `window.rs` (Win32 window, DPI, input, timers), `package.rs` (launcher.ini) |
| GdiBitmap.cs, System.Drawing | `gdi.rs` (DIB + `DrawTextW`, `Tf` = TextFormatFlags), `gdip.rs` (GDI+ flat API) |
| Design.cs | `design.rs` (5 designs x 8 colour sets), `theme.rs` (`Theme.*`: fonts, palette) |
| Launcher do Rafa's `MainWindow.axaml` (RParagon, MIT) | `rafa.rs` (the Rafa design, the default: sidebar, Library, cards), `rafa_configure.rs` (CONFIGURE), `rafa_pages.rs` (Folders, Reports) |
| Animation.cs | `anim.rs` (`Fader`, `Slide`, easing, `mix`) |
| Lang.cs, lang\*.txt | `lang.rs`, `lang/*.txt` (`lang::t`, `lang::f`) |
| Controls.cs, Shell.cs | `controls.rs` (`Control` + `Kind`, `Canvas`), `tile.rs`, `sidebar.rs`, `hero.rs` |
| MainForm*.cs | `main_form.rs` (`App`, layouts, pages), `shot.rs` (PNG renderer) |
| non-UI logic | `logic.rs` (the Play page's model) and `ui_logic/` |

## The start-up splash (Mangrove's own, not from Ignition)
`splash_scene.rs` is the picture (the M rising out of dark water) and writes the design master
`apps/larp/art/splash/mangrove-splash.svg` from the same numbers (`larp launcher-shot rafa splash:svg <file>`; a test
keeps the file current); `splash.rs` plays it on the window from a thread of its own while the launcher starts,
then fades into the launcher (a click or a key skips it). `window.rs` only steps aside (`splash_message`).
Off: `splash = off` in launcher.ini or options.ini, or `LARP_NO_SPLASH=1`. A frame: `larp launcher-shot rafa
splash:<ms> out.png`. What it costs: `LARP_SPLASH_TRACE=1` prints it when the splash ends.

## Framework API for page ports
- `App` (main_form.rs) owns `ctl: Vec<Control>` addressed by `Id`, the `Ids` of the named ones, `hero`
  (background picture + plates), `sidebar`, the `page: Page` (Play, Mods, Saves, Settings, Log, Crash).
- Add a control: `self.add(Kind::...)`; `self.label(font, color, text)` for a label. Position by setting
  `ctl[id].b = Rect::new(..)` inside `layout()` (`layout_showcase/dashboard/library`, the classic layout in
  `layout()`); all sizes go through `self.s(v)` / `z(v)`, which is Ignition's `S()`/`Z()` at the window's scale.
- `show_page(Page)` switches pages; a page's controls are shown or hidden there and in `layout()`. Pages
  without a port show a placeholder card (`card_rect()` is where Ignition puts Settings/Log/Crash cards).
- Painting: `Control::paint(&Canvas, &PaintCtx)`; `Canvas::text/measure/draw_spaced` = `TextRenderer`,
  `Canvas.g` = `Graphics` (GDI+: `fill_rect`, `draw_path`, `draw_image`, `smooth`, ...). Fonts are
  `theme::th().pick("Text Regular", 9.75)` etc. (Helvetica Now, else Arial, per design).
- Animation: `Fader::to(bool)` / `step()`; `Control::needs_frames()` keeps the 60 fps timer running only while
  something moves. Text: always `lang::t("English")`.
- Text boxes: use a Win32 EDIT child (create in `window.rs`) where WinForms had a TextBox.
- Test: `larp launcher-shot <rafa|classic|showcase|dashboard|library> <play|mods|saves|settings|log|crash|best|folders|reports> out.png`
  renders 1400x860 without showing a window (`play:configure` opens the Rafa design's CONFIGURE). Compare
  with Ignition's docs screenshots, and the Rafa design with Launcher do Rafa's `docs/telas`.
- The Rafa design (`rafa.rs`) draws the whole window itself (`App.rafa`); of the controls only the window
  buttons and the account stay. Its other pages are the same page views, painted in its card. Left out of
  the original on purpose: the multi-port library and port downloads, online counters, stars, donations,
  rankings, community, videos, the AI helper, co-op, error reports to its server and its self-updater.
