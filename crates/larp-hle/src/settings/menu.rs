//! The settings menu over the game: toggled with F10, driven by a pad's
//! d-pad or left stick, A and B and the shoulders, or by the keyboard's
//! arrows, Enter, Escape, Tab and the page keys (`crate::modules::gameinput`
//! gives the buttons held at each of its polls). While it is open, and
//! until everything is let go after it closes, the title is given no pad
//! or keyboard input. Drawn by `larp_gpu::overlay`.

use std::time::{Duration, Instant};

use larp_game::settings::{Page, Target, When};
use larp_gpu::overlay::{self, Band, Panel, Row, Span, Tone};

use super::{Pick, State, file, keytab, save, state};

/// The menu's actions, as bits of what is held.
pub const UP: u32 = 1;
pub const DOWN: u32 = 2;
pub const LEFT: u32 = 4;
pub const RIGHT: u32 = 8;
pub const CONFIRM: u32 = 0x10;
pub const BACK: u32 = 0x20;
pub const PREV_PAGE: u32 = 0x40;
pub const NEXT_PAGE: u32 = 0x80;
pub const TOGGLE: u32 = 0x100;

const DIRECTIONS: u32 = UP | DOWN | LEFT | RIGHT;
/// A direction held repeats after this, then this often.
const REPEAT_AFTER: Duration = Duration::from_millis(350);
const REPEAT_EVERY: Duration = Duration::from_millis(90);

const COLUMNS: u16 = 76;
/// Options shown at once; the list scrolls past them.
const VISIBLE: usize = 14;
const LABEL_AT: u16 = 2;
const VALUE_AT: u16 = 34;
const WHEN_AT: u16 = 60;
/// Rows of the selected option's description.
const ABOUT_ROWS: usize = 2;
/// Rows of when its change takes effect.
const EFFECT_ROWS: usize = 2;

#[derive(Default)]
pub(super) struct Menu {
    open: bool,
    page: usize,
    /// Per page: the option the cursor is on and the first one shown.
    cursor: [usize; 2],
    top: [usize; 2],
    /// While a value is being chosen: its index in the option's picks
    /// (0 the default).
    edit: Option<usize>,
    /// What was held at the last poll.
    held: u32,
    /// The direction repeating and when it repeats next.
    repeat: Option<(u32, Instant)>,
    /// Closed: the title gets nothing until all is let go, or until this
    /// time ([`SWALLOW_FOR`]).
    swallow_until: Option<Instant>,
    /// A line for the next panel (a refused change).
    note: Option<String>,
    /// The Keys page (mouse and keyboard bindings).
    keys: keytab::Page,
    /// The reset row was confirmed once: the next confirm resets ([`reset_all`]).
    confirm_reset: bool,
}

const PAGES: [Page; 2] = [Page::Picture, Page::Untested];
/// The pages' names, the options' pages first; the Keys page last.
const PAGE_NAMES: [&str; 3] = ["Picture", "Untested", "Keys"];
/// The Keys page's index.
const KEYS_PAGE: usize = 2;

/// The options of page `page`, by index into the state's: not one given
/// at the launch alone.
fn on_page(s: &State, page: usize) -> Vec<usize> {
    (0..s.opts.len())
        .filter(|&i| s.opts[i].def.page == PAGES[page] && !s.opts[i].def.at_launch())
        .collect()
}

/// The last row of each options page: every option back to default ([`reset_all`]).
const RESET_ROW: usize = usize::MAX;
const RESET_LABEL: &str = "Reset all to defaults";
const RESET_ABOUT: &str = "Every option of the Picture and Untested pages back to default (the console's own values; the key bindings stay). Press A/Enter twice.";

/// The rows of page `page`: its options, then the reset row.
fn rows_of(s: &State, page: usize) -> Vec<usize> {
    let mut list = on_page(s, page);
    list.push(RESET_ROW);
    list
}

/// Every option set in the file (not fixed by the environment) back to default, as one
/// change each ([`change`]): the title's own fields are queued and given together at the
/// manager's next update, the layer's at once.
fn reset_all(s: &mut State) {
    let all: Vec<usize> = (0..s.opts.len())
        .filter(|&i| !s.opts[i].def.at_launch() && s.opts[i].env.is_none() && s.opts[i].wanted.is_some())
        .collect();
    for &o in &all {
        change(s, o, None);
    }
    println!("settings       menu: reset to defaults: {} options set back to default", all.len());
    s.menu.note = Some(if all.is_empty() {
        "Every option was already at default.".to_owned()
    } else {
        format!("{} options set back to default (those marked next start: when the game starts again).", all.len())
    });
}

/// Where `pick` stands in an option's picks: the default first.
fn index(pick: Pick) -> usize {
    pick.map_or(0, |i| i + 1)
}

fn pick(index: usize) -> Pick {
    index.checked_sub(1)
}

/// The menu's share of a poll of the input: `held`, the actions held now,
/// and whether anything at all is pressed. True if the title is to get no
/// input from this poll.
pub fn input(held: u32, anything: bool) -> bool {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return false;
    };
    let pressed = held & !s.menu.held;
    s.menu.held = held;
    // A wait for a key on the Keys page takes every poll (F10 and Esc too).
    if s.menu.open && s.menu.keys.capturing() {
        if s.menu.keys.poll_capture(held & BACK != 0) {
            show(s);
        }
        return true;
    }
    if pressed & TOGGLE != 0 {
        println!("menu           F10: {} ({} page)", if s.menu.open { "closed" } else { "opened" }, PAGE_NAMES[s.menu.page]);
        if s.menu.open {
            close(s);
        } else {
            s.menu.open = true;
            s.menu.swallow_until = None;
            if s.menu.page == KEYS_PAGE {
                s.menu.keys.opened();
            }
            show(s);
        }
        return true;
    }
    if !s.menu.open {
        if let Some(until) = s.menu.swallow_until
            && anything
            && Instant::now() < until
        {
            return true;
        }
        s.menu.swallow_until = None;
        return false;
    }
    let now = Instant::now();
    let mut act = pressed;
    match s.menu.repeat {
        _ if pressed & DIRECTIONS != 0 => {
            let d = pressed & DIRECTIONS;
            s.menu.repeat = Some((d & d.wrapping_neg(), now + REPEAT_AFTER));
        }
        Some((d, _)) if held & d == 0 => s.menu.repeat = None,
        Some((d, at)) if now >= at => {
            act |= d;
            s.menu.repeat = Some((d, now + REPEAT_EVERY));
        }
        _ => {}
    }
    if act != 0 {
        // Each action the menu takes (the keyboard's only with the game's window in front).
        println!("menu           {} page: {}", PAGE_NAMES[s.menu.page], action_names(act));
        act_on(s, act);
        if s.menu.open {
            show(s);
        }
    }
    true
}

/// The actions of `act` by name, for the log.
fn action_names(act: u32) -> String {
    [(UP, "up"), (DOWN, "down"), (LEFT, "left"), (RIGHT, "right"), (CONFIRM, "confirm"), (BACK, "back"), (PREV_PAGE, "previous page"), (NEXT_PAGE, "next page")]
        .iter()
        .filter(|(bit, _)| act & bit != 0)
        .map(|(_, name)| *name)
        .collect::<Vec<_>>()
        .join(" + ")
}

fn close(s: &mut State) {
    s.menu.open = false;
    s.menu.edit = None;
    s.menu.repeat = None;
    s.menu.note = None;
    s.menu.swallow_until = Some(Instant::now() + SWALLOW_FOR);
    overlay::hide();
}

/// How long after the menu closes the title gets no input while something
/// is still held (the press that closed it, and what moved its cursor):
/// with no limit, a key or button stuck down, or a stick that drifts,
/// left the title with no input at all (DelusionFix).
const SWALLOW_FOR: Duration = Duration::from_millis(400);

fn act_on(s: &mut State, act: u32) {
    let page = s.menu.page;
    if page == KEYS_PAGE {
        s.menu.note = None;
        if act & (LEFT | RIGHT) != 0 && s.menu.keys.on_setting() {
            s.menu.keys.step(act & RIGHT != 0);
        } else if act & (LEFT | PREV_PAGE) != 0 {
            s.menu.page = page - 1;
        } else if act & (RIGHT | NEXT_PAGE) != 0 {
            s.menu.page = 0;
        } else if act & BACK != 0 {
            close(s);
        } else {
            s.menu.keys.act(act & UP != 0, act & DOWN != 0, act & CONFIRM != 0);
        }
        return;
    }
    let list = rows_of(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let Some(&o) = list.get(at) else { return };
    s.menu.note = None;
    let confirmed_once = std::mem::take(&mut s.menu.confirm_reset);
    if o == RESET_ROW && act & CONFIRM != 0 {
        if confirmed_once {
            reset_all(s);
        } else {
            s.menu.confirm_reset = true;
            s.menu.note = Some("Press A/Enter again to set every option back to default.".to_owned());
        }
        return;
    }
    if let Some(e) = s.menu.edit {
        let n = s.opts[o].def.choices.len() + 1;
        if act & (UP | LEFT) != 0 {
            s.menu.edit = Some((e + n - 1) % n);
        } else if act & (DOWN | RIGHT) != 0 {
            s.menu.edit = Some((e + 1) % n);
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            change(s, o, pick(e));
        } else if act & BACK != 0 {
            s.menu.edit = None;
        }
        return;
    }
    if act & UP != 0 {
        s.menu.cursor[page] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[page] = (at + 1) % list.len();
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (page + PAGE_NAMES.len() - 1) % PAGE_NAMES.len();
        if s.menu.page == KEYS_PAGE {
            s.menu.keys.opened();
        }
        return;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (page + 1) % PAGE_NAMES.len();
        if s.menu.page == KEYS_PAGE {
            s.menu.keys.opened();
        }
        return;
    } else if act & CONFIRM != 0 {
        // An option the start gave by its variable (the launcher's frame generation, render size,
        // Light mode) is the player's to change here too (the user, 12-12: "let people do what they
        // want"): the choice overrides the variable for this run and is saved to the file.
        if let Some(var) = s.opts[o].def.env.filter(|_| s.opts[o].env.is_some()) {
            s.menu.note = Some(format!("Started with {var}; a choice here overrides it for this run and is saved."));
        }
        s.menu.edit = Some(index(s.opts[o].wanted));
    } else if act & BACK != 0 {
        close(s);
        return;
    }
    // The cursor's row stays in view.
    let page = s.menu.page;
    let at = s.menu.cursor[page];
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + VISIBLE {
        *top = at + 1 - VISIBLE;
    }
}

/// The file's value of option `o` becomes `to`: written to the file at
/// once, and given to the title at once or at the next start.
fn change(s: &mut State, o: usize, to: Pick) {
    // The title's own upscaler takes only its console's output size: refused while this run's
    // size is ours (a tester's crash at 2560x1440 on a Series S, 2026-12-08).
    if matches!(s.opts[o].def.target, Target::Upscaler)
        && to.is_some_and(|i| s.opts[o].def.choices[i].value == 0.0)
        && super::output_is_ours(s)
    {
        s.menu.note = Some("The game's own upscaler takes only the console's output size: kept as it is.".to_owned());
        println!("settings       menu: {} off refused: the output size is not the console's", s.opts[o].def.key);
        return;
    }
    let opt = &mut s.opts[o];
    if opt.wanted == to && opt.env.is_none() {
        return;
    }
    // the start's variable gives way to the player's choice for the rest of the run
    if let Some((text, _)) = opt.env.take() {
        println!("settings       menu: {} was {text} from {}; F10's choice overrides it", opt.def.key, opt.def.env.unwrap_or("the environment"));
    }
    let (was, def) = (opt.text(opt.wanted), opt.def);
    opt.wanted = to;
    let text = to.map_or("default", |i| def.choices[i].text);
    s.file.set(def.key, text, def.page);
    let saved = match save(&s.path, &s.file.text()) {
        Ok(()) => format!("written to {}", s.path.display()),
        Err(e) => format!("not written to {} ({e})", s.path.display()),
    };
    let when = match super::give(s, o, to) {
        w @ (When::Now | When::Reset) if !def.target.in_block() => {
            if w == When::Now { "at once, by the layer" } else { "at the title's frame reset, which the layer asks for" }
                .to_owned()
        }
        When::Now => "at once".to_owned(),
        When::Reset => "at once, by the title's frame reset".to_owned(),
        When::Start(why) => format!("at the next start ({why})"),
    };
    let opt = &s.opts[o];
    println!(
        "settings       menu: {} {} -> {}, {when}; {saved}",
        def.key,
        was,
        opt.text(to)
    );
}

/// Words of `text` in lines of at most `width` characters.
pub(super) fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let line = lines.last_mut().expect("one line at least");
        if !line.is_empty() && line.len() + 1 + word.len() > width {
            lines.push(word.to_owned());
        } else {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    lines
}

fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
    Span {
        column,
        text: text.into(),
        tone,
    }
}

fn row(band: Band, spans: Vec<Span>) -> Row {
    Row { band, spans }
}

fn rule() -> Row {
    row(Band::Rule, Vec::new())
}

fn when_text(when: When) -> (&'static str, Tone) {
    match when {
        When::Now => ("now", Tone::Now),
        When::Reset => ("now, resets", Tone::Now),
        When::Start(_) => ("next start", Tone::Later),
    }
}

/// The panel for the menu as it stands, shown from the next present.
fn show(s: &State) {
    let page = s.menu.page;
    let mut rows = Vec::new();
    let mut title = vec![span(1, "Settings", Tone::Heading)];
    let mut column = 40;
    for (i, name) in PAGE_NAMES.iter().enumerate() {
        let tone = if i == page { Tone::Value } else { Tone::Dim };
        let text = if i == page {
            format!("[{name}]")
        } else {
            format!(" {name} ")
        };
        let width = text.len() as u16 + 2;
        title.push(span(column, text, tone));
        column += width;
    }
    rows.push(row(Band::Title, title));
    if page == KEYS_PAGE {
        rows.extend(s.menu.keys.rows(COLUMNS));
        overlay::show(Panel { columns: COLUMNS, rows });
        return;
    }
    let list = rows_of(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let top = s.menu.top[page];
    let about_page = match PAGES[page] {
        Page::Picture => "Read in the title's code.",
        Page::Untested => "Read by the title; their effect on this host is not known.",
    };
    rows.push(row(
        Band::Plain,
        vec![
            span(1, about_page, Tone::Dim),
            span(WHEN_AT + 6, format!("{}/{}", at + 1, list.len()), Tone::Dim),
        ],
    ));
    rows.push(rule());
    for slot in 0..VISIBLE {
        let Some(&o) = list.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let selected = top + slot == at;
        if o == RESET_ROW {
            let mut spans = vec![span(LABEL_AT, RESET_LABEL, if selected { Tone::Heading } else { Tone::Text })];
            if selected && s.menu.confirm_reset {
                spans.push(span(VALUE_AT, "A/Enter again", Tone::Later));
            }
            rows.push(row(if selected { Band::Selected } else { Band::Plain }, spans));
            continue;
        }
        let opt = &s.opts[o];
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let mut spans = vec![span(LABEL_AT, opt.def.label, label_tone)];
        match (&opt.env, s.menu.edit.filter(|_| selected)) {
            (Some((text, _)), None) => {
                spans.push(span(VALUE_AT, text.clone(), Tone::Fixed));
                spans.push(span(WHEN_AT, "environment", Tone::Fixed));
            }
            (_, Some(e)) => {
                spans.push(span(
                    VALUE_AT,
                    format!("< {} >", opt.text(pick(e))),
                    Tone::Value,
                ));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
            (None, None) => {
                spans.push(span(VALUE_AT, opt.text(opt.wanted), Tone::Value));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
        }
        rows.push(row(
            if selected {
                Band::Selected
            } else {
                Band::Plain
            },
            spans,
        ));
    }
    rows.push(rule());
    let on_reset = list.get(at) == Some(&RESET_ROW);
    let selected = list.get(at).filter(|&&o| o != RESET_ROW).map(|&o| &s.opts[o]);
    let mut about = if on_reset {
        wrap(RESET_ABOUT, (COLUMNS - 2) as usize)
    } else {
        selected.map_or_else(Vec::new, |o| wrap(o.def.about, (COLUMNS - 2) as usize))
    };
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }
    let (effect, effect_tone, state_line) = match selected {
        Some(o) => match (&o.env, o.def.env) {
            (Some((text, _)), Some(var)) => (
                format!("Started with {var}={text}; A/Enter to choose another value for this run (saved to the file)."),
                Tone::Fixed,
                String::new(),
            ),
            _ => {
                let when = o.when(s.live);
                let tone = if matches!(when, When::Now | When::Reset) {
                    Tone::Now
                } else {
                    Tone::Later
                };
                let running = if o.wanted != o.running && !matches!(when, When::Now | When::Reset) {
                    format!("This run: {}.", o.text(o.running))
                } else {
                    super::ours_status(o.def.target)
                };
                (file::when(when), tone, running)
            }
        },
        None => (String::new(), Tone::Dim, String::new()),
    };
    let mut effect = wrap(&effect, (COLUMNS - 2) as usize);
    effect.resize(EFFECT_ROWS, String::new());
    for line in effect.into_iter().take(EFFECT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, effect_tone)]));
    }
    let line = s.menu.note.clone().unwrap_or(state_line);
    rows.push(row(Band::Plain, vec![span(1, line, Tone::Later)]));
    if s.manager.is_none() && selected.is_some_and(|o| o.def.target.in_block()) {
        let last = rows.len() - 1;
        rows[last] = row(
            Band::Plain,
            vec![span(
                1,
                "No hooks for this build: the title's settings are not changed.",
                Tone::Fixed,
            )],
        );
    }
    rows.push(rule());
    let hints = if s.menu.edit.is_some() {
        "Left/Right choose   A/Enter set   B/Esc cancel"
    } else {
        "Up/Down move   Left/Right page   A/Enter change   B/Esc close   F10 hide"
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    overlay::show(Panel {
        columns: COLUMNS,
        rows,
    });
}
