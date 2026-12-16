//! The drain diet's trace (`LARP_DRAINDIET_TRACE=<folder>`, with
//! `LARP_DRAINDIET` set) and its replay (`larp drain-replay`).
//!
//! A trace is what the trackers of the title's lists were told, list by
//! list, for a few frames from where a bench stop's hold begins: every
//! barrier call with its class and values, every command with its accesses,
//! every cut. Replayed through a fresh tracker it gives the counts the game
//! gave, and with one rule changed what that rule would give (the what-ifs
//! of the design):
//!
//! - S2: an owed entry orders only commands that touch the buffer it names;
//! - S3: a call of texture entries between equal layouts is owed like a
//!   buffer-only call;
//! - S4: a draw's read of "every buffer" meets nothing (an upper bound for
//!   exact buffer reads of draws).
//!
//! The events, their text and the replay are pure. The file is written by
//! the lists' threads, a list at a time, when the list closes.

use std::fmt::Write as _;

use super::model::{Acc, CallClass, NowWhy, Res, Tex, Tuple, Why};
use super::track::{Counts, Tag, Tracker};

/// One thing the tracker of a title list was told.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Event {
    /// The list is reset.
    Start,
    /// More about the call that comes next, for the what-ifs: the title
    /// memory its buffer entries name (first byte and the byte after the
    /// last; `(0, u64::MAX)`: not known), the textures of its texture
    /// entries, and whether every texture entry keeps its host layout with
    /// no twin copied and no texture taken into use (`wide`: also the
    /// entries between two unordered-access layouts, which
    /// `NowWhy::SameLayoutTexture` leaves out).
    Extra { named: Vec<(u64, u64)>, textures: Vec<usize>, wide: bool },
    /// A title barrier call.
    Call { class: CallClass, tuples: Vec<Tuple> },
    /// A command: its program, where the reads of an indirect record begin
    /// among its accesses (`usize::MAX`: none), what names its access set.
    Work { who: u32, record: usize, tag: Option<Tag>, accs: Vec<Acc> },
    /// The command before, again.
    Repeat(Tag),
    /// A command of a program the fallback table keeps blind.
    Kept(u32),
    /// The call that comes next may not be owed: the bisect switch's
    /// budget is used up.
    Spent,
    /// A call comes that cannot carry the owed calls: they go first.
    Apart,
    /// Work of the layer's own.
    Own,
    /// A layout change of a texture was sent; a texture was restated.
    LayoutChanged(usize),
    Restated(usize),
    /// A cut (a wait, a value write, a query, the close, an unannounced
    /// reach of the host list).
    Cut(Why),
}

/// The first line of a trace file.
const HEAD: &str = "draindiet trace 1";

fn class_text(class: CallClass) -> String {
    match class {
        CallClass::BufferOnly => "b".to_owned(),
        CallClass::Empty => "e".to_owned(),
        CallClass::Now(why) => format!("n{}", why as usize),
    }
}

const NOW: [NowWhy; NowWhy::COUNT] = [
    NowWhy::Layout,
    NowWhy::SameLayoutTexture,
    NowWhy::Twin,
    NowWhy::Zeros,
    NowWhy::Unknown,
    NowWhy::Sync,
    NowWhy::Legacy,
];

const WHY: [Why; Why::COUNT] = [
    Why::History,
    Why::Write,
    Why::ReadThenWrite,
    Why::BlindReader,
    Why::BlindWriter,
    Why::OwnWork,
    Why::Indirect,
    Why::Cut,
    Why::ListEnd,
    Why::Cap,
    Why::Keep,
    Why::Budget,
];

fn acc_text(out: &mut String, acc: Acc) {
    out.push(if acc.write { 'w' } else { 'r' });
    let _ = match acc.res {
        Res::Range(from, to) => write!(out, "R{from:x}-{to:x}"),
        Res::Texture(id, tex) => write!(
            out,
            "T{id:x}{}",
            match tex {
                Tex::Target => 't',
                Tex::Unordered => 'u',
                Tex::Plain => 'p',
            }
        ),
        Res::Readable => write!(out, "D"),
        Res::Shader => write!(out, "S"),
        Res::All => write!(out, "A"),
    };
}

fn tag_text(tag: Tag) -> String {
    format!("{:x}.{:x}.{:x}", tag[0], tag[1], tag[2])
}

/// The events of one title list as the lines of a trace file, into `out`.
pub(crate) fn write_list(out: &mut String, events: &[Event]) {
    out.push_str("list\n");
    for event in events {
        let _ = match event {
            Event::Start => writeln!(out, "s"),
            Event::Extra { named, textures, wide } => {
                let _ = write!(out, "x {}", u8::from(*wide));
                for (from, to) in named {
                    let _ = write!(out, " n{from:x}-{to:x}");
                }
                for texture in textures {
                    let _ = write!(out, " t{texture:x}");
                }
                writeln!(out)
            }
            Event::Call { class, tuples } => {
                let _ = write!(out, "b {}", class_text(*class));
                for t in tuples {
                    let _ = write!(out, " {:x}.{:x}.{:x}.{:x}", t.sync[0], t.sync[1], t.access[0], t.access[1]);
                }
                writeln!(out)
            }
            Event::Work { who, record, tag, accs } => {
                let record = if *record == usize::MAX { "-".to_owned() } else { record.to_string() };
                let _ = write!(out, "w {who} {record} {}", tag.map_or("-".to_owned(), tag_text));
                for &acc in accs {
                    out.push(' ');
                    acc_text(out, acc);
                }
                writeln!(out)
            }
            Event::Repeat(tag) => writeln!(out, "r {}", tag_text(*tag)),
            Event::Own => writeln!(out, "o"),
            Event::Kept(who) => writeln!(out, "k {who}"),
            Event::Spent => writeln!(out, "m"),
            Event::Apart => writeln!(out, "a"),
            Event::LayoutChanged(texture) => writeln!(out, "l {texture:x}"),
            Event::Restated(texture) => writeln!(out, "p {texture:x}"),
            Event::Cut(why) => writeln!(out, "c {}", *why as usize),
        };
    }
}

/// A trace read back.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(crate) struct Trace {
    /// The frames its lists were recorded in.
    pub(crate) frames: u32,
    pub(crate) lists: Vec<Vec<Event>>,
    /// The programs' names by their number.
    pub(crate) names: Vec<(u32, String)>,
}

fn hex(s: &str) -> Option<u64> {
    u64::from_str_radix(s, 16).ok()
}

fn pair(s: &str) -> Option<(u64, u64)> {
    let (a, b) = s.split_once('-')?;
    Some((hex(a)?, hex(b)?))
}

fn tag_of(s: &str) -> Option<Tag> {
    let mut parts = s.split('.').map(hex);
    let tag = [parts.next()?? as usize, parts.next()?? as usize, parts.next()?? as usize];
    parts.next().is_none().then_some(tag)
}

fn acc_of(s: &str) -> Option<Acc> {
    let write = match s.as_bytes().first()? {
        b'w' => true,
        b'r' => false,
        _ => return None,
    };
    let rest = &s[1..];
    let res = match rest.as_bytes().first()? {
        b'R' => {
            let (from, to) = pair(&rest[1..])?;
            Res::Range(from, to)
        }
        b'T' => {
            let tex = match rest.as_bytes().last()? {
                b't' => Tex::Target,
                b'u' => Tex::Unordered,
                b'p' => Tex::Plain,
                _ => return None,
            };
            Res::Texture(hex(rest.get(1..rest.len() - 1)?)? as usize, tex)
        }
        b'D' if rest.len() == 1 => Res::Readable,
        b'S' if rest.len() == 1 => Res::Shader,
        b'A' if rest.len() == 1 => Res::All,
        _ => return None,
    };
    Some(Acc { res, write })
}

fn event_of(line: &str) -> Option<Event> {
    let mut words = line.split(' ');
    let kind = words.next()?;
    Some(match kind {
        "s" => Event::Start,
        "o" => Event::Own,
        "m" => Event::Spent,
        "a" => Event::Apart,
        "k" => Event::Kept(words.next()?.parse().ok()?),
        "x" => {
            let wide = match words.next()? {
                "0" => false,
                "1" => true,
                _ => return None,
            };
            let (mut named, mut textures) = (Vec::new(), Vec::new());
            for word in words {
                match word.as_bytes().first()? {
                    b'n' => named.push(pair(&word[1..])?),
                    b't' => textures.push(hex(&word[1..])? as usize),
                    _ => return None,
                }
            }
            return Some(Event::Extra { named, textures, wide });
        }
        "b" => {
            let class = words.next()?;
            let class = match class.as_bytes().first()? {
                b'b' if class.len() == 1 => CallClass::BufferOnly,
                b'e' if class.len() == 1 => CallClass::Empty,
                b'n' => CallClass::Now(*NOW.get(class[1..].parse::<usize>().ok()?)?),
                _ => return None,
            };
            let mut tuples = Vec::new();
            for word in words {
                let mut v = word.split('.').map(|v| hex(v).and_then(|v| u32::try_from(v).ok()));
                let tuple = Tuple { sync: [v.next()??, v.next()??], access: [v.next()??, v.next()??] };
                if v.next().is_some() {
                    return None;
                }
                tuples.push(tuple);
            }
            return Some(Event::Call { class, tuples });
        }
        "w" => {
            let who = words.next()?.parse().ok()?;
            let record = match words.next()? {
                "-" => usize::MAX,
                n => n.parse().ok()?,
            };
            let tag = match words.next()? {
                "-" => None,
                t => Some(tag_of(t)?),
            };
            let accs = words.map(acc_of).collect::<Option<Vec<Acc>>>()?;
            return Some(Event::Work { who, record, tag, accs });
        }
        "r" => Event::Repeat(tag_of(words.next()?)?),
        "l" => Event::LayoutChanged(hex(words.next()?)? as usize),
        "p" => Event::Restated(hex(words.next()?)? as usize),
        "c" => Event::Cut(*WHY.get(words.next()?.parse::<usize>().ok()?)?),
        _ => return None,
    })
    .filter(|_| words.next().is_none())
}

/// Reads a trace file's text. An error names the line.
pub(crate) fn parse(text: &str) -> Result<Trace, String> {
    let mut lines = text.lines().enumerate();
    match lines.next() {
        Some((_, HEAD)) => {}
        _ => return Err(format!("not a drain diet trace (its first line is not {HEAD:?})")),
    }
    let mut trace = Trace::default();
    for (at, line) in lines {
        let bad = || format!("line {}: {line:?} is not understood", at + 1);
        if line.is_empty() {
            continue;
        }
        if line == "list" {
            trace.lists.push(Vec::new());
        } else if let Some(frames) = line.strip_prefix("frames ") {
            trace.frames = frames.parse().map_err(|_| bad())?;
        } else if let Some(program) = line.strip_prefix("program ") {
            let (who, name) = program.split_once(' ').ok_or_else(bad)?;
            trace.names.push((who.parse().map_err(|_| bad())?, name.to_owned()));
        } else {
            let event = event_of(line).ok_or_else(bad)?;
            trace.lists.last_mut().ok_or_else(|| format!("line {}: an event before the first list", at + 1))?.push(event);
        }
    }
    Ok(trace)
}

/// Which rules a replay changes.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct WhatIf {
    /// S2: an owed entry orders only what touches the buffer it names.
    pub(crate) named_only: bool,
    /// S3: calls of same-layout texture entries are owed.
    pub(crate) same_layout: bool,
    /// S4: a read of every buffer (`Res::Readable`) meets nothing.
    pub(crate) draws_exact: bool,
}

/// The value a same-layout entry of title texture `texture` stands for in
/// a replay under S3: one of its own, equal for equal textures.
fn texture_tuple(texture: usize) -> Tuple {
    Tuple { sync: [u32::MAX, texture as u32], access: [(texture as u64 >> 32) as u32, u32::MAX] }
}

/// One title list's events through a fresh tracker under `what`: what it
/// counted. `sent` is told each host call of owed calls alone that a
/// command forced: why, the program whose earlier access it met, and the
/// command's program.
pub(crate) fn replay(events: &[Event], what: WhatIf, mut sent: impl FnMut(Why, u32, u32)) -> Counts {
    let mut tr = Tracker::new();
    tr.narrow(what.named_only);
    let mut extra: Option<(&[(u64, u64)], &[usize], bool)> = None;
    let mut spent = false;
    let mut accs_kept: Vec<Acc> = Vec::new();
    // (Under S4 a command's accesses change, so a repeat is given whole.)
    let mut last: Option<(u32, Vec<Acc>)> = None;
    for event in events {
        let extra_now = extra.take();
        let may_owe = !std::mem::take(&mut spent);
        match event {
            Event::Start => tr.start(),
            Event::Spent => {
                // (It stands between a call and its extra.)
                extra = extra_now;
                spent = true;
            }
            Event::Apart => {
                tr.apart();
            }
            Event::Kept(who) => {
                if let Some(why) = tr.work_kept(*who) {
                    sent(why, tr.met(), *who);
                }
            }
            Event::Extra { named, textures, wide } => extra = Some((named, textures, *wide)),
            Event::Call { class, tuples } => {
                let (named, textures, wide) = extra_now.unwrap_or((&[], &[], false));
                let owed_texture = what.same_layout
                    && !textures.is_empty()
                    && (*class == CallClass::Now(NowWhy::SameLayoutTexture) || (*class == CallClass::Now(NowWhy::Layout) && wide));
                let (class, tuples) = if owed_texture {
                    let mut all = tuples.clone();
                    all.extend(textures.iter().map(|&t| texture_tuple(t)));
                    (CallClass::BufferOnly, all)
                } else {
                    (*class, tuples.clone())
                };
                if what.named_only && class == CallClass::BufferOnly {
                    let mut names: Vec<Res> = named
                        .iter()
                        .map(|&(from, to)| if (from, to) == (0, u64::MAX) { Res::All } else { Res::Range(from, to) })
                        .collect();
                    if owed_texture {
                        names.extend(textures.iter().map(|&t| Res::Texture(t, Tex::Plain)));
                    }
                    // (A call with no name known names everything.)
                    if names.is_empty() {
                        names.push(Res::All);
                    }
                    tr.name_next(&names);
                }
                tr.barrier_within(class, &tuples, may_owe);
            }
            Event::Work { who, record, tag, accs } => {
                let (accs, record, tag): (&[Acc], usize, Option<Tag>) = if what.draws_exact {
                    accs_kept.clear();
                    accs_kept.extend(accs.iter().copied().filter(|a| *a != Acc::read(Res::Readable)));
                    last = Some((*who, accs_kept.clone()));
                    // (The record's reads keep their place from the end.)
                    let cut = accs.len() - accs_kept.len();
                    (&accs_kept, if *record == usize::MAX { usize::MAX } else { record.saturating_sub(cut) }, None)
                } else {
                    (accs, *record, *tag)
                };
                if let Some(why) = tr.work_tagged(accs, *who, record, tag) {
                    sent(why, tr.met(), *who);
                }
            }
            Event::Repeat(tag) => {
                if what.draws_exact {
                    if let Some((who, accs)) = &last
                        && let Some(why) = tr.work(accs, *who)
                    {
                        sent(why, tr.met(), *who);
                    }
                } else {
                    // (A trace holds a repeat only where the tracker took it.)
                    let taken = tr.repeat(*tag);
                    debug_assert!(taken, "a repeat the tracker does not take");
                }
            }
            Event::Own => {
                tr.own_work();
            }
            Event::LayoutChanged(texture) => tr.layout_changed(*texture),
            Event::Restated(texture) => tr.restated(*texture),
            Event::Cut(why) => {
                tr.cut(*why);
            }
        }
        if !matches!(event, Event::Work { .. } | Event::Repeat(_)) {
            last = None;
        }
    }
    tr.counts
}

/// The what-ifs a report shows, with their names.
const ROWS: [(&str, WhatIf); 5] = [
    ("as traced", WhatIf { named_only: false, same_layout: false, draws_exact: false }),
    ("S2, an owed entry orders only what touches the buffer it names", WhatIf { named_only: true, same_layout: false, draws_exact: false }),
    ("S3, calls of same-layout texture entries owed too", WhatIf { named_only: false, same_layout: true, draws_exact: false }),
    ("S4, draws' reads of buffers meet nothing (an upper bound)", WhatIf { named_only: false, same_layout: false, draws_exact: true }),
    ("S2, S3 and S4 together", WhatIf { named_only: true, same_layout: true, draws_exact: true }),
];

/// What the replay of `trace` (read from `file`) says: per frame, the
/// counts as traced and under each what-if, and the programs on each side
/// of a send as traced.
pub(crate) fn report(trace: &Trace, file: &str) -> String {
    let frames = f64::from(trace.frames.max(1));
    let events: usize = trace.lists.iter().map(Vec::len).sum();
    let mut out = format!(
        "drain diet replay of {file}: {} frames, {} title lists, {events} events\n",
        trace.frames,
        trace.lists.len()
    );
    let name = |who: u32| match trace.names.iter().find(|n| n.0 == who) {
        Some(n) => n.1.clone(),
        None if who == super::track::NOBODY => "(before the list, or the layer)".to_owned(),
        None => format!("(program {who})"),
    };
    let top = |counts: &mut Vec<(u32, u64)>| {
        counts.sort_by_key(|c| (std::cmp::Reverse(c.1), c.0));
        counts.iter().take(8).map(|&(who, n)| format!("{} {:.1}", name(who), n as f64 / frames)).collect::<Vec<_>>().join(", ")
    };
    for (i, (label, what)) in ROWS.iter().enumerate() {
        let mut total = Counts::default();
        let (mut before, mut at): (Vec<(u32, u64)>, Vec<(u32, u64)>) = (Vec::new(), Vec::new());
        for list in &trace.lists {
            let counts = replay(list, *what, |_, met, who| {
                for (counts, who) in [(&mut before, met), (&mut at, who)] {
                    match counts.iter_mut().find(|c| c.0 == who) {
                        Some(c) => c.1 += 1,
                        None => counts.push((who, 1)),
                    }
                }
            });
            total.add(&counts);
        }
        let per = |n: u32| f64::from(n) / frames;
        let (base, host) = (total.calls - total.empty, total.host_calls());
        let _ = writeln!(
            out,
            "{label}: title barrier calls {:.1} a frame; buffer-only {:.1}, owed {:.1}; host calls would be {:.1} against \
             {:.1}: {:.1} fewer",
            per(total.calls),
            per(total.buffer_only),
            per(total.sent_alone + total.joined),
            per(host),
            per(base),
            per(base) - per(host),
        );
        if i == 0 {
            let _ = writeln!(out, "  programs before a send [{}]; at a send [{}]", top(&mut before), top(&mut at));
        }
    }
    out
}

/// The report of the trace file at `path`, or of every `*.trace` file in
/// the folder at `path`.
pub(crate) fn replay_path(path: &std::path::Path) -> std::io::Result<String> {
    let mut files = Vec::new();
    if path.is_dir() {
        for entry in std::fs::read_dir(path)? {
            let file = entry?.path();
            if file.extension().is_some_and(|e| e == "trace") {
                files.push(file);
            }
        }
        files.sort();
    } else {
        files.push(path.to_owned());
    }
    let mut out = String::new();
    for file in &files {
        let text = std::fs::read_to_string(file)?;
        let name = file.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        match parse(&text) {
            Ok(trace) => out.push_str(&report(&trace, &name)),
            Err(e) => {
                let _ = writeln!(out, "drain diet replay of {name}: {e}");
            }
        }
    }
    if files.is_empty() {
        let _ = writeln!(out, "drain diet replay: no .trace file in {}", path.display());
    }
    Ok(out)
}

/// Frames a trace holds from where a stop's hold begins
/// (`LARP_DRAINDIET_TRACE_FRAMES`, 3).
fn frames_wanted() -> u64 {
    std::env::var("LARP_DRAINDIET_TRACE_FRAMES").ok().and_then(|v| v.trim().parse().ok()).filter(|&n| n > 0).unwrap_or(3)
}

/// Where the traces go and which frames the next one holds.
struct Writer {
    folder: std::path::PathBuf,
    frames: u64,
    /// The first presented-frame count of the window (`u64::MAX`: none).
    from: std::sync::atomic::AtomicU64,
    stops: std::sync::atomic::AtomicU32,
    /// The open file and the programs named in it.
    file: std::sync::Mutex<Option<(std::fs::File, Vec<u32>)>>,
}

/// The writer: none without the folder's switch, or with the drain diet's
/// own switch unset.
fn writer() -> Option<&'static Writer> {
    static WRITER: std::sync::OnceLock<Option<Writer>> = std::sync::OnceLock::new();
    WRITER
        .get_or_init(|| {
            let folder = std::env::var_os("LARP_DRAINDIET_TRACE").filter(|f| !f.is_empty())?;
            let writer = Writer {
                folder: folder.into(),
                frames: frames_wanted(),
                from: std::sync::atomic::AtomicU64::new(u64::MAX),
                stops: std::sync::atomic::AtomicU32::new(0),
                file: std::sync::Mutex::new(None),
            };
            tracing::info!(
                "drain diet trace: the title lists reset in the first {} frames of each bench stop's hold are written to \
                 {} (LARP_DRAINDIET_TRACE; `larp drain-replay` reads them)",
                writer.frames,
                writer.folder.display()
            );
            Some(writer)
        })
        .as_ref()
}

/// A bench stop's hold begins (`crate::bench::begin`): with the trace's
/// switch, a new file, for the lists reset in the frames that follow.
/// Nothing with `LARP_DRAINDIET` unset.
pub(crate) fn stop_begins() {
    if !super::on() {
        return;
    }
    let Some(writer) = writer() else { return };
    use std::io::Write as _;
    use std::sync::atomic::Ordering::Relaxed;
    let stop = writer.stops.fetch_add(1, Relaxed) + 1;
    let path = writer.folder.join(format!("draindiet-stop{stop:02}.trace"));
    let made = std::fs::create_dir_all(&writer.folder)
        .and_then(|()| std::fs::File::create(&path))
        .and_then(|mut file| writeln!(file, "{HEAD}\nframes {}", writer.frames).map(|()| file));
    let mut open = writer.file.lock().unwrap_or_else(|e| e.into_inner());
    match made {
        Ok(file) => {
            *open = Some((file, Vec::new()));
            writer.from.store(crate::queue::presented() + 1, Relaxed);
            tracing::info!("drain diet trace: stop {stop} goes to {}", path.display());
        }
        Err(e) => {
            *open = None;
            writer.from.store(u64::MAX, Relaxed);
            tracing::warn!(error = %e, "drain diet trace: {} could not be made", path.display());
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The lists traced by this thread's tests, in place of the file.
    static CAUGHT: std::cell::RefCell<Option<Vec<Vec<Event>>>> = const { std::cell::RefCell::new(None) };
}

/// Traces every list this thread's tests reset from here.
#[cfg(test)]
pub(crate) fn catch() {
    CAUGHT.set(Some(Vec::new()));
}

/// The lists traced since [`catch`]; no more are.
#[cfg(test)]
pub(crate) fn caught() -> Vec<Vec<Event>> {
    CAUGHT.take().unwrap_or_default()
}

/// Whether a list reset now is traced (asked with `LARP_DRAINDIET` set).
pub(crate) fn wanted() -> bool {
    #[cfg(test)]
    if CAUGHT.with_borrow(Option::is_some) {
        return true;
    }
    let Some(writer) = writer() else { return false };
    let from = writer.from.load(std::sync::atomic::Ordering::Relaxed);
    from != u64::MAX && (from..from + writer.frames).contains(&crate::queue::presented())
}

/// A traced list's events go to the open file, with the names of the
/// programs it names first.
pub(crate) fn give(events: &[Event]) {
    #[cfg(test)]
    if CAUGHT.with_borrow_mut(|c| c.as_mut().map(|c| c.push(events.to_vec())).is_some()) {
        return;
    }
    let Some(writer) = writer() else { return };
    use std::io::Write as _;
    let mut text = String::new();
    let mut open = writer.file.lock().unwrap_or_else(|e| e.into_inner());
    let Some((file, named)) = open.as_mut() else { return };
    for event in events {
        if let Event::Work { who, .. } | Event::Kept(who) = event
            && !named.contains(who)
        {
            named.push(*who);
            let _ = writeln!(text, "program {who} {}", super::glue::name(*who).replace('\n', " "));
        }
    }
    write_list(&mut text, events);
    if let Err(e) = file.write_all(text.as_bytes()) {
        tracing::warn!(error = %e, "drain diet trace: a list could not be written; the trace ends here");
        *open = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Tuple = Tuple { sync: [0x80, 0x80], access: [0x10, 0x80] };
    const U: Tuple = Tuple { sync: [0x80, 0x100], access: [0x10, 0x80] };
    const A: Res = Res::Range(0x1000, 0x2000);
    const B: Res = Res::Range(0x2000, 0x3000);

    fn every_event() -> Vec<Event> {
        vec![
            Event::Start,
            Event::Extra { named: vec![(0x1000, 0x2000), (0, u64::MAX)], textures: vec![0x7000, 0x7fff_0000_1234], wide: true },
            Event::Extra { named: Vec::new(), textures: Vec::new(), wide: false },
            Event::Call { class: CallClass::BufferOnly, tuples: vec![T, Tuple::FULL] },
            Event::Call { class: CallClass::Empty, tuples: Vec::new() },
            Event::Call { class: CallClass::Now(NowWhy::Legacy), tuples: Vec::new() },
            Event::Call { class: CallClass::Now(NowWhy::Layout), tuples: vec![Tuple { sync: [u32::MAX, 0], access: [1, u32::MAX] }] },
            Event::Work {
                who: 7,
                record: usize::MAX,
                tag: Some([1, usize::MAX, 0x7ff0_1234_5678]),
                accs: vec![
                    Acc::read(Res::Readable),
                    Acc::read(Res::Shader),
                    Acc::write(Res::All),
                    Acc::write(Res::Texture(0x7000, Tex::Target)),
                    Acc::read(Res::Texture(0x7100, Tex::Unordered)),
                    Acc::write(Res::Texture(usize::MAX, Tex::Plain)),
                    Acc::read(Res::Range(0, u64::MAX)),
                ],
            },
            Event::Work { who: u32::MAX, record: 2, tag: None, accs: Vec::new() },
            Event::Repeat([1, 2, 3]),
            Event::Own,
            Event::Kept(7),
            Event::Spent,
            Event::Apart,
            Event::LayoutChanged(0x7000),
            Event::Restated(usize::MAX),
            Event::Cut(Why::Cut),
            Event::Cut(Why::ListEnd),
            Event::Cut(Why::OwnWork),
        ]
    }

    #[test]
    fn every_event_is_read_back_as_it_was_written() {
        let events = every_event();
        let mut text = format!("{HEAD}\nframes 3\nprogram 7 CS_Test[00aa] with spaces\n");
        write_list(&mut text, &events);
        write_list(&mut text, &[]);
        write_list(&mut text, &events[..3]);
        let trace = parse(&text).expect("a trace");
        assert_eq!(trace.frames, 3);
        assert_eq!(trace.names, [(7, "CS_Test[00aa] with spaces".to_owned())]);
        assert_eq!(trace.lists, [events.clone(), Vec::new(), events[..3].to_vec()]);
        // Every reason and every class has its number.
        for (i, why) in WHY.iter().enumerate() {
            assert_eq!(*why as usize, i);
            assert_eq!(event_of(&format!("c {i}")), Some(Event::Cut(*why)));
        }
        for (i, why) in NOW.iter().enumerate() {
            assert_eq!(*why as usize, i);
            assert_eq!(event_of(&format!("b n{i}")), Some(Event::Call { class: CallClass::Now(*why), tuples: Vec::new() }));
        }
    }

    #[test]
    fn a_file_that_is_no_trace_or_holds_a_line_not_understood_is_refused_with_the_line() {
        assert!(parse("").unwrap_err().contains("not a drain diet trace"));
        assert!(parse("draindiet trace 2\n").unwrap_err().contains("not a drain diet trace"));
        assert_eq!(parse(&format!("{HEAD}\ns\n")).unwrap_err(), "line 2: an event before the first list");
        for bad in [
            "q", "s 1", "o o", "m 1", "a 1", "k", "k x", "c 12", "c", "b", "b n7", "b b 1.2.3", "b b 1.2.3.4.5", "b b 1.2.3.100000000", "w 1 - -  ", "w 1 - - xA",
            "w 1 - - rT7000", "w 1 - - rR1000", "w 1 - 1.2 rA", "w x - - rA", "r 1.2", "l", "p zz", "x 2", "x 1 q1-2", "frames x",
            "program 7",
        ] {
            let err = parse(&format!("{HEAD}\nlist\n{bad}\n")).unwrap_err();
            assert!(err.starts_with("line 3: "), "{bad:?}: {err}");
        }
    }

    fn work(who: u32, accs: &[Acc]) -> Event {
        Event::Work { who, record: usize::MAX, tag: None, accs: accs.to_vec() }
    }

    fn call(class: CallClass, tuples: &[Tuple]) -> Event {
        Event::Call { class, tuples: tuples.to_vec() }
    }

    const NONE: WhatIf = WhatIf { named_only: false, same_layout: false, draws_exact: false };

    fn host_calls(events: &[Event], what: WhatIf) -> u32 {
        replay(events, what, |_, _, _| {}).host_calls()
    }

    #[test]
    fn a_replay_tells_who_was_on_each_side_of_a_send() {
        let events = [
            call(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]),
            work(11, &[Acc::write(A)]),
            call(CallClass::BufferOnly, &[T]),
            work(12, &[Acc::write(B)]),
            work(13, &[Acc::read(A)]),
            Event::Cut(Why::ListEnd),
        ];
        let mut sends = Vec::new();
        let counts = replay(&events, NONE, |why, met, who| sends.push((why, met, who)));
        assert_eq!(sends, [(Why::Write, 11, 13)]);
        assert_eq!((counts.calls, counts.commands, counts.host_calls()), (2, 3, 2));
    }

    #[test]
    fn under_s2_an_owed_entry_orders_only_what_touches_the_buffer_it_names() {
        // A writes A; the title's entry names B; then a reader of A.
        let stream = |named: Vec<(u64, u64)>, reader: Res| {
            vec![
                call(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]),
                work(11, &[Acc::write(A), Acc::write(B)]),
                Event::Extra { named, textures: Vec::new(), wide: false },
                call(CallClass::BufferOnly, &[T]),
                work(12, &[Acc::read(reader)]),
                work(13, &[Acc::read(Res::Texture(9, Tex::Plain))]),
                Event::Cut(Why::ListEnd),
            ]
        };
        let s2 = WhatIf { named_only: true, ..NONE };
        let sends = |events: &[Event], what| replay(events, what, |_, _, _| {}).sends;
        // As traced the reader of A sends the call: which buffer the entry
        // names is not looked at.
        let events = stream(vec![(0x2000, 0x3000)], A);
        assert_eq!(sends(&events, NONE)[Why::Write as usize], 1);
        // Under S2 it passes: the entry names B, the reader touches A. The
        // call goes at the list's end.
        assert_eq!(sends(&events, s2)[Why::Write as usize], 0);
        assert_eq!(sends(&events, s2)[Why::ListEnd as usize], 1);
        // A reader of the named buffer does not pass, nor one of a class of
        // memory, nor any reader when what the entry names is not known.
        assert_eq!(sends(&stream(vec![(0x2000, 0x3000)], B), s2)[Why::Write as usize], 1);
        assert_eq!(sends(&stream(vec![(0x2000, 0x3000)], Res::Readable), s2)[Why::BlindReader as usize], 1);
        assert_eq!(sends(&stream(vec![(0, u64::MAX)], A), s2)[Why::Write as usize], 1);
        assert_eq!(sends(&stream(Vec::new(), A), s2)[Why::Write as usize], 1);
        // Two calls owed: each entry's name counts.
        let mut events = stream(vec![(0x2000, 0x3000)], A);
        events.splice(4..4, [Event::Extra { named: vec![(0x1800, 0x1900)], textures: Vec::new(), wide: false }, call(CallClass::BufferOnly, &[T])]);
        assert_eq!(sends(&events, s2)[Why::Write as usize], 1);
    }

    #[test]
    fn under_s3_a_call_of_same_layout_texture_entries_is_owed() {
        let s3 = WhatIf { same_layout: true, ..NONE };
        let stream = |class: CallClass, wide: bool, textures: Vec<usize>| {
            vec![
                call(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]),
                call(CallClass::Now(NowWhy::Layout), &[T]),
                work(11, &[Acc::write(A)]),
                // (The texture's value is sent once: history is behind it.)
                Event::Extra { named: Vec::new(), textures: textures.clone(), wide },
                call(class, &[T]),
                work(12, &[Acc::write(A)]),
                Event::Extra { named: Vec::new(), textures, wide },
                call(class, &[T]),
                work(13, &[Acc::read(B)]),
                call(CallClass::Now(NowWhy::Layout), &[]),
                Event::Cut(Why::ListEnd),
            ]
        };
        let same = CallClass::Now(NowWhy::SameLayoutTexture);
        // As traced both go where the title made them: five host calls.
        let events = stream(same, true, vec![0x7000]);
        assert_eq!(host_calls(&events, NONE), 5);
        // Under S3 the first is sent before the next command (its texture's
        // value was never sent, and the command writes what was written
        // before it), the second is owed, passed by the reader of B and
        // joined into the layout call: four.
        let counts = replay(&events, s3, |_, _, _| {});
        assert_eq!((counts.host_calls(), counts.buffer_only, counts.joined), (4, 2, 1));
        assert_eq!(counts.sends[Why::Write as usize], 1);
        // A layout call counts only when every entry keeps its layout.
        let layout = CallClass::Now(NowWhy::Layout);
        assert_eq!(host_calls(&stream(layout, true, vec![0x7000]), s3), 4);
        assert_eq!(host_calls(&stream(layout, false, vec![0x7000]), s3), 5);
        // A call with no texture named is left as it is.
        assert_eq!(host_calls(&stream(same, true, Vec::new()), s3), 5);
        // Two textures have two values.
        assert_ne!(texture_tuple(0x7000), texture_tuple(0x7100));
        assert_ne!(texture_tuple(0x1_0000_7000), texture_tuple(0x7000));
    }

    #[test]
    fn under_s4_a_read_of_every_buffer_meets_nothing() {
        let s4 = WhatIf { draws_exact: true, ..NONE };
        let draw = [Acc::read(Res::Readable), Acc::write(Res::Texture(9, Tex::Target))];
        let tag = [1, 2, 3];
        let events = [
            call(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]),
            work(11, &[Acc::write(A)]),
            call(CallClass::BufferOnly, &[T]),
            Event::Work { who: 21, record: usize::MAX, tag: Some(tag), accs: draw.to_vec() },
            Event::Repeat(tag),
            Event::Repeat(tag),
            // An indirect execution of draws: its record's read stays.
            call(CallClass::BufferOnly, &[U]),
            Event::Work { who: 21, record: 2, tag: None, accs: [&draw[..], &[Acc::read(A)]].concat() },
            Event::Cut(Why::ListEnd),
        ];
        let traced = replay(&events, NONE, |_, _, _| {});
        // (As traced each call is sent by a reader of every buffer: the
        // first draw, and the indirect execution.)
        assert_eq!((traced.commands, traced.sends[Why::BlindReader as usize]), (5, 2));
        assert_eq!(traced.host_calls(), 3);
        let mut sends = Vec::new();
        let counts = replay(&events, s4, |why, met, who| sends.push((why, met, who)));
        // The draws pass the call; the indirect execution's read of its
        // record, written before both calls, sends them, as one.
        assert_eq!(counts.commands, 5);
        assert_eq!(sends, [(Why::Indirect, 11, 21)]);
        assert_eq!((counts.host_calls(), counts.sent_alone), (2, 2));
    }

    #[test]
    fn a_replay_keeps_what_the_fallback_and_the_budget_did() {
        let events = [
            call(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]),
            work(11, &[Acc::write(A)]),
            Event::Extra { named: vec![(0x2000, 0x3000)], textures: Vec::new(), wide: true },
            call(CallClass::BufferOnly, &[T]),
            Event::Kept(12),
            call(CallClass::BufferOnly, &[T]),
            Event::Extra { named: vec![(0x2000, 0x3000)], textures: Vec::new(), wide: true },
            Event::Spent,
            call(CallClass::BufferOnly, &[U]),
            Event::Cut(Why::ListEnd),
        ];
        let mut sends = Vec::new();
        let counts = replay(&events, NONE, |why, met, who| sends.push((why, met, who)));
        assert_eq!(sends, [(Why::Keep, 11, 12)]);
        assert_eq!((counts.sends[Why::Keep as usize], counts.sends[Why::Budget as usize], counts.sent_alone), (1, 1, 3));
        assert_eq!((counts.commands, counts.host_calls()), (2, 3));
        // The extra of a call with the budget used up is still its own;
        // under S2 a blind command passes a call that names memory
        // nothing before it touched.
        let s2 = replay(&events, WhatIf { named_only: true, ..NONE }, |_, _, _| {});
        assert_eq!((s2.host_calls(), s2.sends[Why::Keep as usize], s2.sends[Why::Budget as usize]), (2, 0, 1));
    }

    #[test]
    fn the_report_gives_each_what_if_per_frame() {
        let list = vec![
            call(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]),
            work(11, &[Acc::write(A)]),
            call(CallClass::BufferOnly, &[T]),
            work(12, &[Acc::read(Res::Readable)]),
            call(CallClass::BufferOnly, &[T]),
            work(13, &[Acc::read(B)]),
            Event::Cut(Why::ListEnd),
        ];
        let trace = Trace { frames: 2, lists: vec![list.clone(), list], names: vec![(11, "CS_A".to_owned()), (12, "PS_B".to_owned())] };
        let text = report(&trace, "x.trace");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 7, "{text}");
        assert_eq!(lines[0], "drain diet replay of x.trace: 2 frames, 2 title lists, 14 events");
        assert_eq!(
            lines[1],
            "as traced: title barrier calls 3.0 a frame; buffer-only 2.0, owed 2.0; host calls would be 3.0 against 3.0: 0.0 \
             fewer"
        );
        assert_eq!(lines[2], "  programs before a send [CS_A 1.0]; at a send [PS_B 1.0]");
        assert!(lines[3].starts_with("S2, "), "{text}");
        assert!(lines[4].starts_with("S3, "), "{text}");
        // Under S4 the reader of every buffer passes the first call, and
        // both go as one at the list's end.
        assert!(lines[5].starts_with("S4, ") && lines[5].ends_with("host calls would be 2.0 against 3.0: 1.0 fewer"), "{text}");
        assert!(lines[6].starts_with("S2, S3 and S4 together: "), "{text}");
    }

    #[test]
    fn a_trace_file_and_a_folder_of_them_are_replayed() {
        let folder = std::env::temp_dir().join(format!("larp-draindiet-trace-test-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut text = format!("{HEAD}\nframes 1\n");
        write_list(&mut text, &[call(CallClass::BufferOnly, &[T]), Event::Cut(Why::ListEnd)]);
        std::fs::write(folder.join("b.trace"), &text).unwrap();
        std::fs::write(folder.join("a.trace"), "nothing").unwrap();
        std::fs::write(folder.join("other.txt"), "nothing").unwrap();
        let one = replay_path(&folder.join("b.trace")).unwrap();
        assert!(one.starts_with("drain diet replay of b.trace: 1 frames, 1 title lists, 2 events\nas traced: "), "{one}");
        let all = replay_path(&folder).unwrap();
        assert!(all.starts_with("drain diet replay of a.trace: not a drain diet trace"), "{all}");
        assert!(all.ends_with(&one), "{all}");
        assert!(!all.contains("other.txt"));
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(replay_path(&folder).is_err());
    }
}
