//! The drain diet's tracker: follows one title list in the title's order
//! and decides, for each of the title's barrier calls, whether the host
//! needs it where the title made it. Pure: no D3D12, no globals, no locks.
//!
//! A buffer-only call is owed. It is sent, with every other call owed, just
//! before the first command that conflicts with an access made before the
//! newest owed call and not yet behind each owed value. No entry is
//! dropped, and a call is never sent later than a command it could order.
//!
//! The tracker follows its own decisions: after `Owe` it takes the call as
//! not sent, after a send as sent. So what it counts while nothing is
//! regrouped is what regrouping would do.

use super::model::{Acc, BLIND, CallClass, Decision, NowWhy, Res, Tuple, Why};
use super::trace::Event;

/// The most accesses held; past it the oldest half become one write of
/// everything.
pub(crate) const PEND_MOST: usize = 128;
/// The most calls owed at once, and the most entries in them.
pub(crate) const OWED_CALLS_MOST: usize = 16;
pub(crate) const OWED_TUPLES_MOST: usize = 64;
/// The most distinct values whose last send is remembered; one more counts
/// as never sent.
const SENT_MOST: usize = 64;

/// The stamp of what ran before the list.
const HISTORY: u32 = 1;
/// `who` of an access that is no one command's (history, folded accesses,
/// the layer's own work).
pub(crate) const NOBODY: u32 = u32::MAX;

const ALL_WRITE: Acc = Acc::write(Res::All);

/// What names a command's access set to the tracker, for a command that
/// may come many times in a row with the same set (the draws of a pass):
/// equal tags, equal accesses. Whoever gives it sees to that.
pub(crate) type Tag = [usize; 3];

/// The last command, where it may be repeated ([`Tracker::repeat`]).
#[derive(Clone, Copy, Debug)]
struct Last {
    tag: Tag,
    who: u32,
    exact: bool,
    /// Repeats of it not yet written into the accesses' stamps.
    more: u32,
}

/// One distinct access not yet known to be behind every barrier value.
#[derive(Clone, Copy, Debug)]
struct Pend {
    acc: Acc,
    /// The last command that made it.
    stamp: u32,
    /// The last command that made it before the newest owed call (0: none).
    below: u32,
    /// The program of the last command that made it.
    who: u32,
}

/// What a tracker counted. `buffer_only` = `sent_alone` + `joined`;
/// the host calls regrouping leaves are `now` and `sends` summed, against
/// `calls` - `empty` today.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Counts {
    /// Title barrier calls, and of them buffer-only and empty ones.
    pub(crate) calls: u32,
    pub(crate) buffer_only: u32,
    pub(crate) empty: u32,
    /// Calls sent where the title made them, by reason.
    pub(crate) now: [u32; NowWhy::COUNT],
    /// Host calls made of owed calls alone, by reason, and the owed calls
    /// in them.
    pub(crate) sends: [u32; Why::COUNT],
    pub(crate) sent_alone: u32,
    /// Owed calls that went with a call sent where the title made it.
    pub(crate) joined: u32,
    /// Commands, and of them those whose every access is exact.
    pub(crate) commands: u32,
    pub(crate) exact: u32,
    /// Work of the layer's own, cuts, and folds of the oldest accesses.
    pub(crate) own_work: u32,
    pub(crate) cuts: u32,
    pub(crate) folds: u32,
}

impl Counts {
    /// Host barrier calls with regrouping.
    pub(crate) fn host_calls(&self) -> u32 {
        self.now.iter().sum::<u32>() + self.sends.iter().sum::<u32>()
    }

    /// `other` is counted too.
    pub(crate) fn add(&mut self, other: &Counts) {
        self.calls += other.calls;
        self.buffer_only += other.buffer_only;
        self.empty += other.empty;
        (0..NowWhy::COUNT).for_each(|i| self.now[i] += other.now[i]);
        (0..Why::COUNT).for_each(|i| self.sends[i] += other.sends[i]);
        self.sent_alone += other.sent_alone;
        self.joined += other.joined;
        self.commands += other.commands;
        self.exact += other.exact;
        self.own_work += other.own_work;
        self.cuts += other.cuts;
        self.folds += other.folds;
    }
}

pub(crate) struct Tracker {
    /// The last stamp given: one per command, call and send, from 2.
    stamp: u32,
    pend: Vec<Pend>,
    /// The stamps of the calls owed, in the title's order, and their
    /// entries.
    owed: Vec<u32>,
    owed_tuples: Vec<Tuple>,
    /// The smallest last send over the owed entries (never sent: 0). Held
    /// while calls are owed: a send empties them.
    horizon: u32,
    /// The last stamp at which a host call held each value.
    sent: Vec<(Tuple, u32)>,
    /// The program of the access that forced the last send.
    met: u32,
    /// The last command and its accesses, while nothing came after it.
    last: Option<Last>,
    last_accs: Vec<Acc>,
    /// The replay's what-if S2 (`super::trace`): an owed call orders only
    /// what touches the memory it names. Never set on a title list.
    narrow: bool,
    /// What the next call names, and what the owed calls name.
    next_names: Vec<Res>,
    owed_names: Vec<Res>,
    /// What the tracker is told, while the list is traced (`super::trace`).
    log: Option<Vec<Event>>,
    pub(crate) counts: Counts,
}

impl Default for Tracker {
    fn default() -> Tracker {
        Tracker::new()
    }
}

impl Tracker {
    pub(crate) fn new() -> Tracker {
        let mut tracker = Tracker {
            stamp: HISTORY,
            pend: Vec::new(),
            owed: Vec::new(),
            owed_tuples: Vec::new(),
            horizon: u32::MAX,
            sent: Vec::new(),
            met: NOBODY,
            last: None,
            last_accs: Vec::new(),
            narrow: false,
            next_names: Vec::new(),
            owed_names: Vec::new(),
            log: None,
            counts: Counts::default(),
        };
        tracker.restart();
        tracker
    }

    /// From here what the tracker is told is kept ([`Tracker::traced`]).
    pub(crate) fn trace(&mut self) {
        self.log = Some(Vec::new());
    }

    /// What the tracker was told since [`Tracker::trace`] (none: it is not
    /// traced); it is traced no more.
    pub(crate) fn traced(&mut self) -> Option<Vec<Event>> {
        self.log.take()
    }

    /// Whether what the tracker is told is kept.
    #[inline]
    pub(crate) fn tracing(&self) -> bool {
        self.log.is_some()
    }

    /// More about the call that comes next, into the trace.
    pub(crate) fn note_extra(&mut self, extra: Event) {
        if let Some(log) = &mut self.log {
            log.push(extra);
        }
    }

    /// The what-if S2 of a replay: with `narrow`, an owed call orders only
    /// commands and earlier accesses that both touch memory it names
    /// ([`Tracker::name_next`]). (Per owed call it would be the accesses
    /// before that call; here all owed names count for the accesses before
    /// the newest call, which sends no later.)
    pub(crate) fn narrow(&mut self, narrow: bool) {
        self.narrow = narrow;
    }

    /// What the next call names (for [`Tracker::narrow`]); a call given no
    /// name names everything.
    pub(crate) fn name_next(&mut self, names: &[Res]) {
        self.next_names.clear();
        self.next_names.extend_from_slice(names);
    }

    /// The list is reset: nothing is owed, nothing was sent, and all that
    /// ran before is one write of everything.
    pub(crate) fn start(&mut self) {
        if let Some(log) = &mut self.log {
            log.push(Event::Start);
        }
        self.restart();
    }

    fn restart(&mut self) {
        self.last = None;
        self.stamp = HISTORY;
        self.pend.clear();
        self.pend.push(Pend { acc: ALL_WRITE, stamp: HISTORY, below: 0, who: NOBODY });
        self.owed.clear();
        self.owed_tuples.clear();
        self.horizon = u32::MAX;
        self.sent.clear();
        self.next_names.clear();
        self.owed_names.clear();
    }

    /// How many calls are owed.
    pub(crate) fn owed(&self) -> usize {
        self.owed.len()
    }

    /// The program of the access that forced the last send ([`NOBODY`]:
    /// none, or no one command's).
    pub(crate) fn met(&self) -> u32 {
        self.met
    }

    fn next(&mut self) -> u32 {
        self.stamp += 1;
        self.stamp
    }

    /// The repeats of the last command ([`Tracker::repeat`]) are written
    /// down: each took a stamp, and its accesses were last made at the
    /// newest of them. (What lies between is seen by nobody: no call and
    /// no other command came between the repeats.)
    fn flush(&mut self) {
        let Some(last) = self.last.as_mut() else {
            return;
        };
        if last.more == 0 {
            return;
        }
        let (more, who) = (std::mem::take(&mut last.more), last.who);
        self.stamp += more;
        let (stamp, accs) = (self.stamp, &self.last_accs);
        for p in self.pend.iter_mut().filter(|p| accs.contains(&p.acc)) {
            (p.stamp, p.who) = (stamp, who);
        }
    }

    /// Something other than a repeat of the last command comes: its
    /// repeats are written down, and it can be repeated no more.
    fn settle(&mut self) {
        self.flush();
        self.last = None;
    }

    /// The command before this one, with nothing between, was given `tag`
    /// ([`Tracker::work_tagged`]) and this one makes the same accesses: it
    /// is counted and nothing else is looked at. It can force no send: the
    /// command before it met nothing the owed calls order, or sent them,
    /// and since then no call was owed and no access was added but its
    /// own. False: not so, and the command must be given whole.
    #[inline]
    pub(crate) fn repeat(&mut self, tag: Tag) -> bool {
        match self.last.as_mut() {
            Some(last) if last.tag == tag => {
                last.more += 1;
                self.counts.commands += 1;
                self.counts.exact += u32::from(last.exact);
                if let Some(log) = &mut self.log {
                    log.push(Event::Repeat(tag));
                }
                true
            }
            _ => false,
        }
    }

    fn sent_at(&self, tuple: &Tuple) -> u32 {
        self.sent.iter().find(|s| s.0 == *tuple).map_or(0, |s| s.1)
    }

    /// A host call holds `tuples` at `stamp`.
    fn mark(sent: &mut Vec<(Tuple, u32)>, tuples: &[Tuple], stamp: u32) {
        for tuple in tuples {
            if let Some(s) = sent.iter_mut().find(|s| s.0 == *tuple) {
                s.1 = stamp;
            } else if sent.len() < SENT_MOST {
                sent.push((*tuple, stamp));
            }
        }
    }

    /// One host call of the owed calls and `more`: their values are sent
    /// now, nothing is owed. A full barrier among them orders everything
    /// before it.
    fn send(&mut self, more: &[Tuple]) {
        let stamp = self.next();
        Self::mark(&mut self.sent, &self.owed_tuples, stamp);
        Self::mark(&mut self.sent, more, stamp);
        if more.contains(&Tuple::FULL) || self.owed_tuples.contains(&Tuple::FULL) {
            self.pend.clear();
        }
        self.owed.clear();
        self.owed_tuples.clear();
        self.owed_names.clear();
        self.horizon = u32::MAX;
    }

    /// The owed calls go as one host call of their own.
    fn send_owed(&mut self, why: Why) {
        self.counts.sends[why as usize] += 1;
        self.counts.sent_alone += self.owed.len() as u32;
        self.send(&[]);
    }

    /// A title barrier call of `class` whose entries the host would get as
    /// `tuples` (for a call with texture entries: its buffer entries').
    #[cfg(test)]
    pub(crate) fn barrier(&mut self, class: CallClass, tuples: &[Tuple]) -> Decision {
        self.barrier_within(class, tuples, true)
    }

    /// [`Tracker::barrier`]; with `may_owe` false no call is owed any
    /// more (the bisect switch's budget is used up): a buffer-only call
    /// goes now, with all that is owed, as one host call
    /// ([`Why::Budget`]).
    pub(crate) fn barrier_within(&mut self, class: CallClass, tuples: &[Tuple], may_owe: bool) -> Decision {
        self.settle();
        if let Some(log) = &mut self.log {
            if !may_owe && class == CallClass::BufferOnly {
                log.push(Event::Spent);
            }
            log.push(Event::Call { class, tuples: tuples.to_vec() });
        }
        self.counts.calls += 1;
        let decision = self.decide(class, tuples, may_owe);
        self.next_names.clear();
        decision
    }

    fn decide(&mut self, class: CallClass, tuples: &[Tuple], may_owe: bool) -> Decision {
        match class {
            CallClass::Empty => {
                self.counts.empty += 1;
                Decision::Nothing
            }
            CallClass::BufferOnly => {
                self.counts.buffer_only += 1;
                let with_owed = self.owed.len() as u32;
                let full = self.owed.len() >= OWED_CALLS_MOST || self.owed_tuples.len() + tuples.len() > OWED_TUPLES_MOST;
                if full || !may_owe {
                    // Too much owed, or nothing may be: all of it and
                    // this call, as one.
                    self.counts.sends[if full { Why::Cap } else { Why::Budget } as usize] += 1;
                    self.counts.sent_alone += with_owed + 1;
                    self.send(tuples);
                    return Decision::SendNow { with_owed };
                }
                let stamp = self.next();
                self.owed.push(stamp);
                self.owed_tuples.extend_from_slice(tuples);
                if self.narrow {
                    if self.next_names.is_empty() {
                        self.owed_names.push(Res::All);
                    }
                    self.owed_names.extend_from_slice(&self.next_names);
                }
                let least = tuples.iter().map(|t| self.sent_at(t)).min().unwrap_or(u32::MAX);
                self.horizon = self.horizon.min(least);
                // Every access so far is before the newest owed call.
                for p in &mut self.pend {
                    p.below = p.stamp;
                }
                Decision::Owe
            }
            CallClass::Now(why) => {
                self.counts.now[why as usize] += 1;
                let with_owed = self.owed.len() as u32;
                self.counts.joined += with_owed;
                self.send(tuples);
                Decision::SendNow { with_owed }
            }
        }
    }

    /// Whether a command of `accs` conflicts with an access the owed calls
    /// could order it behind: one made before the newest owed call and
    /// after the last time every owed value was sent.
    fn meets(&mut self, accs: &[Acc]) -> Option<Why> {
        self.meets_at(accs).map(|m| m.0)
    }

    /// [`Tracker::meets`], and which of `accs` it was.
    fn meets_at(&mut self, accs: &[Acc]) -> Option<(Why, usize)> {
        if self.owed.is_empty() {
            return None;
        }
        for p in self.pend.iter().filter(|p| p.below > self.horizon) {
            // (Under S2 both must touch memory an owed call names: as
            // readers or writers, and a target as any use of its texture.)
            let named = |res: Res| {
                !self.narrow
                    || self.owed_names.iter().any(|&n| match (n, res) {
                        (Res::Texture(a, _), Res::Texture(b, _)) => a == b,
                        _ => n.meets(res),
                    })
            };
            if self.narrow && !named(p.acc.res) {
                continue;
            }
            if let Some((at, a)) = accs.iter().enumerate().find(|(_, a)| a.conflicts(p.acc) && named(a.res)) {
                self.met = p.who;
                let why = if p.below == HISTORY {
                    Why::History
                } else if !a.res.exact() {
                    if a.write { Why::BlindWriter } else { Why::BlindReader }
                } else if !p.acc.res.exact() {
                    if p.acc.write { Why::BlindWriter } else { Why::BlindReader }
                } else if p.acc.write {
                    Why::Write
                } else {
                    Why::ReadThenWrite
                };
                return Some((why, at));
            }
        }
        None
    }

    /// The accesses `accs` were made by the command at `stamp`.
    fn note(&mut self, accs: &[Acc], stamp: u32, who: u32) {
        for &acc in accs {
            match self.pend.iter_mut().find(|p| p.acc == acc) {
                Some(p) => (p.stamp, p.who) = (stamp, who),
                None => self.pend.push(Pend { acc, stamp, below: 0, who }),
            }
        }
        if self.pend.len() > PEND_MOST {
            self.fold();
        }
    }

    /// The oldest half of the accesses become one write of everything, at
    /// the newest stamps among them: it conflicts with all they did.
    fn fold(&mut self) {
        self.counts.folds += 1;
        self.pend.sort_unstable_by_key(|p| p.stamp);
        let n = self.pend.len() / 2;
        let (stamp, below) = self.pend[..n].iter().fold((0, 0), |m, p| (m.0.max(p.stamp), m.1.max(p.below)));
        self.pend.drain(..n);
        match self.pend.iter_mut().find(|p| p.acc == ALL_WRITE) {
            Some(p) => (p.stamp, p.below) = (p.stamp.max(stamp), p.below.max(below)),
            None => self.pend.push(Pend { acc: ALL_WRITE, stamp, below, who: NOBODY }),
        }
    }

    /// A command of the title's that makes the accesses `accs`, of program
    /// `who`. `Some`: the owed calls are sent first, as one host call.
    pub(crate) fn work(&mut self, accs: &[Acc], who: u32) -> Option<Why> {
        self.work_marked(accs, who, usize::MAX)
    }

    /// [`Tracker::work`] of an indirect execution: its accesses from
    /// `record` on are the reads of its record and its counter. A send
    /// they force (of what ran in this list) is said as [`Why::Indirect`].
    pub(crate) fn work_marked(&mut self, accs: &[Acc], who: u32, record: usize) -> Option<Why> {
        self.work_tagged(accs, who, record, None)
    }

    /// [`Tracker::work_marked`] of a command whose access set is named by
    /// `tag` (none: by nothing): the same command again, with nothing
    /// between, may be given as [`Tracker::repeat`].
    pub(crate) fn work_tagged(&mut self, accs: &[Acc], who: u32, record: usize, tag: Option<Tag>) -> Option<Why> {
        self.settle();
        if let Some(log) = &mut self.log {
            log.push(Event::Work { who, record, tag, accs: accs.to_vec() });
        }
        let exact = accs.iter().all(|a| a.res.exact());
        let folds = self.counts.folds;
        self.counts.commands += 1;
        self.counts.exact += u32::from(exact);
        let why = self.meets_at(accs).map(|(why, at)| match why {
            Why::Write if at >= record => Why::Indirect,
            why => why,
        });
        if let Some(why) = why {
            self.send_owed(why);
        }
        let stamp = self.next();
        self.note(accs, stamp, who);
        // (A fold may have put its accesses into one that meets them.)
        if let Some(tag) = tag
            && self.counts.folds == folds
        {
            self.last = Some(Last { tag, who, exact, more: 0 });
            self.last_accs.clear();
            self.last_accs.extend_from_slice(accs);
        }
        why
    }

    /// Work of the layer's own that the tracker does not model: it reads
    /// and writes everything. `Some`: the owed calls are sent first.
    pub(crate) fn own_work(&mut self) -> Option<Why> {
        self.settle();
        if let Some(log) = &mut self.log {
            log.push(Event::Own);
        }
        self.counts.own_work += 1;
        let why = self.meets(&BLIND).map(|_| Why::OwnWork);
        if let Some(why) = why {
            self.send_owed(why);
        }
        let stamp = self.next();
        self.note(&BLIND, stamp, NOBODY);
        why
    }

    /// A call of the title's comes that goes where the title made it and
    /// cannot carry the owed calls in its own host call (the pipeline
    /// sync, a legacy transition: the layer records them by other means):
    /// the owed calls are sent first, as one host call of their own,
    /// counted with the cuts' ([`Why::Cut`]). Nothing becomes history.
    /// Whether any were owed.
    pub(crate) fn apart(&mut self) -> bool {
        self.settle();
        if let Some(log) = &mut self.log {
            log.push(Event::Apart);
        }
        let sent = !self.owed.is_empty();
        if sent {
            self.send_owed(Why::Cut);
        }
        sent
    }

    /// A command of program `who`, which the fallback table keeps blind:
    /// it reads and writes everything. `Some` ([`Why::Keep`]): the owed
    /// calls are sent first.
    pub(crate) fn work_kept(&mut self, who: u32) -> Option<Why> {
        self.settle();
        if let Some(log) = &mut self.log {
            log.push(Event::Kept(who));
        }
        self.counts.commands += 1;
        let why = self.meets(&BLIND).map(|_| Why::Keep);
        if let Some(why) = why {
            self.send_owed(why);
        }
        let stamp = self.next();
        self.note(&BLIND, stamp, who);
        why
    }

    /// A layout change of title texture `texture` was sent: the accesses
    /// made to it before are finished (D3D12 requires it).
    pub(crate) fn layout_changed(&mut self, texture: usize) {
        self.settle();
        if let Some(log) = &mut self.log {
            log.push(Event::LayoutChanged(texture));
        }
        self.pend.retain(|p| !matches!(p.acc.res, Res::Texture(id, _) if id == texture));
    }

    /// The title's entry gives title texture `texture` another layout,
    /// and it cannot be said that the host recorded the change: the
    /// accesses made to it before stay pending, as made in a plain layout,
    /// which every later use of the texture and every class of memory a
    /// shader reads meets. (As a target or through an unordered view they
    /// would be out of the reach of a reader that comes behind the entry.)
    pub(crate) fn restated(&mut self, texture: usize) {
        self.settle();
        if let Some(log) = &mut self.log {
            log.push(Event::Restated(texture));
        }
        let mut i = 0;
        while i < self.pend.len() {
            let p = self.pend[i];
            let Res::Texture(id, tex) = p.acc.res else {
                i += 1;
                continue;
            };
            if id != texture || tex == super::model::Tex::Plain {
                i += 1;
                continue;
            }
            let acc = Acc { res: Res::Texture(id, super::model::Tex::Plain), write: p.acc.write };
            // (One entry a distinct access.)
            if let Some(at) = self.pend.iter().position(|q| q.acc == acc) {
                let q = &mut self.pend[at];
                if p.stamp > q.stamp {
                    (q.stamp, q.who) = (p.stamp, p.who);
                }
                q.below = q.below.max(p.below);
                self.pend.swap_remove(i);
            } else {
                self.pend[i].acc = acc;
                i += 1;
            }
        }
    }

    /// Whether an access to title texture `texture` is pending.
    pub(crate) fn pends_texture(&self, texture: usize) -> bool {
        self.pend.iter().any(|p| matches!(p.acc.res, Res::Texture(id, _) if id == texture))
    }

    /// The list ends, waits, or records something that is no command: the
    /// owed calls are sent (whether there were any), and all before is
    /// history again.
    pub(crate) fn cut(&mut self, why: Why) -> bool {
        self.settle();
        if let Some(log) = &mut self.log {
            log.push(Event::Cut(why));
        }
        self.counts.cuts += 1;
        let sent = !self.owed.is_empty();
        if sent {
            self.send_owed(why);
        }
        self.restart();
        sent
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::Tex;
    use super::*;

    const fn t(n: u32) -> Tuple {
        Tuple { sync: [0x80, 0x80 << n], access: [0x10, 0x80] }
    }
    const A: Res = Res::Range(0x1000, 0x2000);
    const B: Res = Res::Range(0x2000, 0x3000);
    const C: Res = Res::Range(0x3000, 0x4000);
    const OWE: Decision = Decision::Owe;

    /// A tracker in which each of `tuples` was sent once and A was then
    /// written: history is behind them.
    fn warm(tuples: &[Tuple]) -> Tracker {
        let mut tr = Tracker::new();
        assert_eq!(tr.barrier(CallClass::Now(NowWhy::Layout), tuples), Decision::SendNow { with_owed: 0 });
        assert_eq!(tr.work(&[Acc::write(A)], 1), None);
        tr
    }

    #[test]
    fn a_first_call_is_sent_before_the_next_command_for_history() {
        let mut tr = Tracker::new();
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.owed(), 1);
        // Even a command that only reads one range: history wrote everything.
        assert_eq!(tr.work(&[Acc::read(A)], 7), Some(Why::History));
        assert_eq!(tr.owed(), 0);
        assert_eq!(tr.counts.sends[Why::History as usize], 1);
        // Sent once, the same value is behind history from here on.
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::read(B)], 7), None);
        assert_eq!(tr.owed(), 1);
        // Another value was never sent: history counts again.
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(1)]), OWE);
        assert_eq!(tr.work(&[Acc::read(C)], 7), Some(Why::History));
        assert_eq!(tr.counts.sent_alone, 3);
        assert_eq!(tr.counts.host_calls(), 2);
    }

    #[test]
    fn an_owed_call_is_passed_by_commands_that_meet_nothing_before_it() {
        let mut tr = warm(&[t(0)]);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        // B and C were never touched before the call.
        assert_eq!(tr.work(&[Acc::read(B), Acc::write(C)], 2), None);
        // Reading what C's writer wrote: both are after the call.
        assert_eq!(tr.work(&[Acc::read(C)], 3), None);
        assert_eq!(tr.owed(), 1);
        // A was written before the call: its reader needs the call first.
        assert_eq!(tr.work(&[Acc::read(A)], 4), Some(Why::Write));
        assert_eq!(tr.met(), 1);
        assert_eq!(tr.owed(), 0);
    }

    #[test]
    fn a_write_of_what_was_read_before_the_call_sends_it() {
        let mut tr = warm(&[t(0)]);
        assert_eq!(tr.work(&[Acc::read(B)], 2), None);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::read(B)], 3), None, "two reads never conflict");
        assert_eq!(tr.work(&[Acc::write(B)], 4), Some(Why::ReadThenWrite));
    }

    #[test]
    fn classes_of_memory_are_named_as_blind() {
        let mut tr = warm(&[t(0)]);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::read(Res::Readable)], 2), Some(Why::BlindReader));
        assert_eq!(tr.work(&[Acc::write(Res::Shader)], 3), None, "nothing owed");
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::read(B)], 4), Some(Why::BlindWriter));
        // A target is out of a shader's reach, and in reach of everything.
        let mut tr = Tracker::new();
        tr.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]);
        tr.barrier(CallClass::Now(NowWhy::Layout), &[t(0)]);
        assert_eq!(tr.work(&[Acc::write(Res::Texture(9, Tex::Target))], 2), None);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::read(Res::Shader)], 3), None);
        assert_eq!(tr.work(&[Acc::read(Res::All)], 4), Some(Why::BlindReader));
    }

    #[test]
    fn a_command_after_the_newest_owed_call_is_not_before_it() {
        let mut tr = warm(&[t(0)]);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        // B is written after the call, then read: the call is not between.
        assert_eq!(tr.work(&[Acc::write(B)], 2), None);
        assert_eq!(tr.work(&[Acc::read(B)], 3), None);
        // A second call is owed: now B's write is before the newest one.
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::read(B)], 4), Some(Why::Write));
        assert_eq!(tr.counts.sent_alone, 2);
        assert_eq!(tr.counts.host_calls(), 2, "the warm-up call and one for both owed");
    }

    #[test]
    fn the_horizon_is_the_owed_value_sent_longest_ago() {
        let mut tr = Tracker::new();
        tr.barrier(CallClass::Now(NowWhy::Layout), &[t(0)]);
        assert_eq!(tr.work(&[Acc::write(A)], 1), None);
        // t(1) is sent after A's write, t(0) before it.
        tr.barrier(CallClass::Now(NowWhy::Layout), &[t(1)]);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(1)]), OWE);
        assert_eq!(tr.work(&[Acc::read(A)], 2), None, "A's write is behind t(1) already");
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(1), t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::read(A)], 3), Some(Why::Write), "but not behind t(0)");
        // The send was of both values: A's write is behind each now.
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0), t(1)]), OWE);
        assert_eq!(tr.work(&[Acc::read(A)], 4), None);
    }

    #[test]
    fn a_call_that_goes_now_takes_the_owed_calls_along() {
        let mut tr = warm(&[t(0), t(1)]);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(1)]), OWE);
        assert_eq!(tr.barrier(CallClass::Now(NowWhy::Layout), &[]), Decision::SendNow { with_owed: 2 });
        assert_eq!(tr.owed(), 0);
        assert_eq!(tr.counts.joined, 2);
        assert_eq!(tr.counts.sent_alone, 0);
        // Their values count as sent there: A's write is behind them.
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0), t(1)]), OWE);
        assert_eq!(tr.work(&[Acc::read(A)], 2), None);
        // Five calls so far: two host calls made, one call owed.
        assert_eq!(tr.counts.calls - tr.counts.empty, 5);
        assert_eq!(tr.counts.host_calls(), 2);
        assert_eq!(tr.owed(), 1);
    }

    #[test]
    fn a_full_barrier_orders_everything_before_it() {
        let mut tr = Tracker::new();
        assert_eq!(tr.work(&[Acc::write(A)], 1), None);
        assert_eq!(tr.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]), Decision::SendNow { with_owed: 0 });
        // A value never sent, and still nothing before it counts: not
        // history, not A's write.
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(3)]), OWE);
        assert_eq!(tr.work(&[Acc::read(A)], 2), None);
        assert_eq!(tr.work(&[Acc::read(Res::All), Acc::write(Res::All)], 3), None);
        // What came after the full barrier does.
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(3)]), OWE);
        assert_eq!(tr.work(&[Acc::read(B)], 4), Some(Why::BlindWriter));
    }

    #[test]
    fn an_empty_call_is_nothing() {
        let mut tr = warm(&[t(0)]);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.barrier(CallClass::Empty, &[]), Decision::Nothing);
        assert_eq!(tr.owed(), 1);
        assert_eq!(tr.counts.empty, 1);
        assert_eq!(tr.counts.calls, 3);
    }

    #[test]
    fn a_layout_change_finishes_the_accesses_to_its_texture() {
        let mut tr = warm(&[t(0)]);
        assert_eq!(tr.work(&[Acc::write(Res::Texture(5, Tex::Unordered)), Acc::write(Res::Texture(6, Tex::Unordered))], 2), None);
        tr.barrier(CallClass::Now(NowWhy::Layout), &[]);
        tr.layout_changed(5);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::read(Res::Texture(5, Tex::Plain))], 3), None);
        assert_eq!(tr.work(&[Acc::read(Res::Texture(6, Tex::Unordered))], 4), Some(Why::Write));
    }

    #[test]
    fn a_restated_texture_keeps_its_accesses_in_a_plain_layout() {
        let mut tr = warm(&[t(0)]);
        let write = |tex| Acc::write(Res::Texture(5, tex));
        tr.work(&[write(Tex::Target), Acc::read(Res::Texture(5, Tex::Unordered)), write(Tex::Unordered)], 2);
        tr.work(&[write(Tex::Plain), write(Tex::Target), Acc::write(Res::Texture(6, Tex::Target))], 3);
        let before = tr.pend.len();
        tr.restated(5);
        // One entry a distinct access: both writes not in a plain layout
        // join the plain one, which is the newest command's.
        assert_eq!(tr.pend.len(), before - 2);
        assert!(tr.pends_texture(5) && tr.pends_texture(6));
        assert!(tr.pend.iter().all(|p| !matches!(p.acc.res, Res::Texture(5, Tex::Target | Tex::Unordered))));
        let plain = tr.pend.iter().find(|p| p.acc == write(Tex::Plain)).unwrap();
        assert_eq!(plain.who, 3);
        assert!(tr.pend.iter().any(|p| p.acc == Acc::read(Res::Texture(5, Tex::Plain)) && p.who == 2));
        // As targets, the textures are out of the reach of a reader of
        // every readable texture; restated, texture 5 is in it.
        let mut tr = Tracker::new();
        tr.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]);
        tr.barrier(CallClass::Now(NowWhy::Layout), &[t(0)]);
        tr.work(&[write(Tex::Target), Acc::write(Res::Texture(6, Tex::Target))], 2);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::read(Res::Readable)], 3), None);
        tr.restated(5);
        // (The entry came behind the owed call: the write was before it.)
        assert_eq!(tr.work(&[Acc::read(Res::Readable)], 3), Some(Why::BlindReader));
        assert_eq!(tr.met(), 2);
        // Texture 6 was not restated: a draw into it, and a reader, pass.
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::write(Res::Texture(6, Tex::Target)), Acc::read(Res::Readable)], 3), None);
        // A texture with nothing pending: nothing happens.
        tr.restated(77);
        assert_eq!(tr.owed(), 1);
    }

    #[test]
    fn own_work_sends_what_is_owed_unless_nothing_is_before_it() {
        let mut tr = warm(&[t(0)]);
        assert_eq!(tr.own_work(), None, "nothing owed");
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.own_work(), Some(Why::OwnWork));
        // Own work wrote everything: any reader behind an owed call meets it.
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::read(C)], 2), Some(Why::BlindWriter));
        assert_eq!(tr.met(), NOBODY);
        assert_eq!(tr.counts.own_work, 2);
    }

    #[test]
    fn a_cut_sends_what_is_owed_and_makes_history() {
        let mut tr = warm(&[t(0)]);
        assert!(!tr.cut(Why::Cut), "nothing owed, nothing sent");
        assert_eq!(tr.counts.sends, [0; Why::COUNT]);
        // History again: the value sent before the cut does not count.
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert!(tr.cut(Why::ListEnd));
        assert_eq!(tr.counts.sends[Why::ListEnd as usize], 1);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::read(B)], 2), Some(Why::History));
        assert_eq!(tr.counts.cuts, 2);
    }

    #[test]
    fn the_owed_set_is_capped_by_calls_and_by_entries() {
        let mut tr = warm(&[t(0)]);
        for _ in 0..OWED_CALLS_MOST {
            assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        }
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), Decision::SendNow { with_owed: OWED_CALLS_MOST as u32 });
        assert_eq!(tr.owed(), 0);
        assert_eq!(tr.counts.sends[Why::Cap as usize], 1);
        assert_eq!(tr.counts.sent_alone, OWED_CALLS_MOST as u32 + 1);
        // By entries: 3 calls of 30.
        let many = [t(0); 30];
        assert_eq!(tr.barrier(CallClass::BufferOnly, &many), OWE);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &many), OWE);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &many), Decision::SendNow { with_owed: 2 });
        // A call larger than the cap alone goes at once.
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0); OWED_TUPLES_MOST + 1]), Decision::SendNow { with_owed: 0 });
        assert_eq!(tr.counts.sends[Why::Cap as usize], 3);
        assert_eq!(tr.counts.buffer_only, tr.counts.sent_alone + tr.counts.joined);
    }

    #[test]
    fn the_accesses_held_are_capped_and_the_oldest_stay_conflicts() {
        let mut tr = warm(&[t(0)]);
        let range = |i: u64| Res::Range(0x10_0000 + i * 16, 0x10_0000 + i * 16 + 16);
        // 300 distinct ranges read, each once.
        for i in 0..300 {
            assert_eq!(tr.work(&[Acc::read(range(i))], 2), None);
            assert!(tr.pend.len() <= PEND_MOST);
        }
        assert!(tr.counts.folds >= 2);
        // One entry a distinct access.
        for (i, p) in tr.pend.iter().enumerate() {
            assert!(tr.pend[..i].iter().all(|q| q.acc != p.acc));
        }
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        // The oldest were folded into a write of everything: any command
        // meets it, once.
        assert_eq!(tr.work(&[Acc::read(C)], 3), Some(Why::BlindWriter));
        // Sent after it, the value is behind all of it.
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::write(range(0))], 3), None);
    }

    #[test]
    fn one_entry_holds_an_access_made_twice() {
        let mut tr = warm(&[t(0)]);
        let before = tr.pend.len();
        for _ in 0..50 {
            tr.work(&[Acc::read(B), Acc::write(C)], 2);
        }
        assert_eq!(tr.pend.len(), before + 2);
        assert_eq!(tr.counts.exact, 51);
        assert_eq!(tr.counts.commands, 51);
    }

    #[test]
    fn blind_commands_send_every_owed_call_at_the_next_command() {
        // Part 1's stream: every command reads and writes everything.
        let mut tr = Tracker::new();
        for _ in 0..10 {
            assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
            assert!(tr.work(&BLIND, 0).is_some());
        }
        assert_eq!(tr.counts.host_calls(), 10, "nothing is saved between blind commands");
        // Calls with no command between them still join.
        for _ in 0..3 {
            assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        }
        assert!(tr.work(&BLIND, 0).is_some());
        assert_eq!(tr.counts.host_calls(), 11);
        assert_eq!(tr.counts.exact, 0);
    }

    // The random-stream test: a made-up title stream through the tracker,
    // the host stream it decides, and a brute-force oracle over both.

    /// A small generator (xorshift64*): no crate for it.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: u64) -> u64 {
            (self.next() >> 33) % n
        }
        fn one_in(&mut self, n: u64) -> bool {
            self.below(n) == 0
        }
    }

    #[derive(Clone, Debug)]
    enum Item {
        Cmd(Vec<Acc>),
        Own,
        /// A barrier call, and the texture whose layout it changes.
        Call(CallClass, Vec<Tuple>, Option<usize>),
        Cut,
    }

    /// The host stream: commands by their place in the title's stream, and
    /// barrier calls with what they hold.
    #[derive(Clone, Debug, PartialEq)]
    enum Out {
        Cmd(usize),
        Host(Vec<Tuple>),
    }

    fn acc(rng: &mut Rng, blind: u64) -> Acc {
        let res = match rng.below(100) {
            n if n < blind => [Res::Readable, Res::Shader, Res::All][rng.below(3) as usize],
            n if n < blind + 25 => {
                Res::Texture(1 + rng.below(3) as usize, [Tex::Target, Tex::Unordered, Tex::Plain][rng.below(3) as usize])
            }
            _ => {
                let start = 0x1000 * rng.below(6);
                Res::Range(start, start + 0x1000 * (1 + rng.below(2)))
            }
        };
        Acc { res, write: rng.one_in(3) }
    }

    /// A command shaped as the title's are: a draw into one of three
    /// target sets, a copy, a clear, or any accesses at all.
    fn command(rng: &mut Rng, blind: u64) -> Vec<Acc> {
        let range = |rng: &mut Rng| {
            let start = 0x1000 * rng.below(6);
            Res::Range(start, start + 0x1000 * (1 + rng.below(2)))
        };
        let texture = |rng: &mut Rng, tex| Res::Texture(1 + rng.below(3) as usize, tex);
        match rng.below(100) {
            // A draw: it reads what a shader can, writes its targets (one
            // set of the three is the others' textures the other way
            // round), and now and then an unordered view or everything.
            n if n < 30 => {
                let set = rng.below(3) as usize;
                let reads = if rng.below(100) < blind {
                    Res::All
                } else if rng.one_in(2) {
                    Res::Shader
                } else {
                    Res::Readable
                };
                let mut accs = vec![Acc::read(reads)];
                accs.push(Acc::write(Res::Texture(1 + set, Tex::Target)));
                if rng.one_in(2) {
                    accs.push(Acc::write(Res::Texture(1 + (set + 1) % 3, Tex::Target)));
                }
                match rng.below(12) {
                    0 => accs.push(Acc::write(range(rng))),
                    1 => accs.push(Acc::write(texture(rng, Tex::Unordered))),
                    2 => accs.push(Acc::write(Res::All)),
                    _ => {}
                }
                accs
            }
            // A copy or a resolve: one side read, one written, buffers as
            // ranges and textures in a plain layout.
            n if n < 40 => {
                let side = |rng: &mut Rng| if rng.one_in(2) { range(rng) } else { texture(rng, Tex::Plain) };
                vec![Acc::write(side(rng)), Acc::read(side(rng))]
            }
            // A clear: of a bound target, or of a texture that is not.
            n if n < 45 => {
                let tex = if rng.one_in(2) { Tex::Target } else { Tex::Plain };
                vec![Acc::write(texture(rng, tex))]
            }
            _ => (0..1 + rng.below(3)).map(|_| acc(rng, blind)).collect(),
        }
    }

    fn stream(rng: &mut Rng) -> Vec<Item> {
        let len = 8 + rng.below(72);
        // (Some streams have no blind access at all, some many.)
        let blind = [0, 4, 30][rng.below(3) as usize];
        let tuples =
            |rng: &mut Rng, least: u64| (0..least + rng.below(3)).map(|_| t(rng.below(5) as u32)).collect::<Vec<_>>();
        let mut items: Vec<Item> = Vec::new();
        for _ in 0..len {
            let item = match rng.below(100) {
                // The command before, again (the draws of a pass).
                n if n < 12 && matches!(items.last(), Some(Item::Cmd(_))) => items.last().cloned().unwrap(),
                n if n < 55 => Item::Cmd(command(rng, blind)),
                n if n < 78 => Item::Call(CallClass::BufferOnly, tuples(rng, 1), None),
                n if n < 86 => {
                    let why = [NowWhy::Layout, NowWhy::SameLayoutTexture, NowWhy::Legacy][rng.below(3) as usize];
                    let texture = (why == NowWhy::Layout && rng.one_in(2)).then(|| 1 + rng.below(3) as usize);
                    Item::Call(CallClass::Now(why), tuples(rng, 0), texture)
                }
                n if n < 88 => Item::Call(CallClass::Now(NowWhy::Sync), vec![Tuple::FULL], None),
                n if n < 90 => Item::Call(CallClass::Now(NowWhy::Unknown), vec![t(0), Tuple::FULL], None),
                n if n < 93 => Item::Call(CallClass::Empty, Vec::new(), None),
                n if n < 96 => Item::Cut,
                _ => Item::Own,
            };
            items.push(item);
        }
        items
    }

    /// The title stream through a tracker: the host stream, with the owed
    /// calls' entries held as the glue will hold them. `deaf`: the sends a
    /// command asks for are not made and their entries are lost (a broken
    /// regrouping, for the oracle's own test).
    fn run(items: &[Item], deaf: bool) -> (Vec<Out>, Counts) {
        run_with(items, deaf, true).0
    }

    /// [`run`]; `repeats`: a command equal to the one before it is given
    /// as a repeat where the tracker takes it. Also how many it took.
    fn run_with(items: &[Item], deaf: bool, repeats: bool) -> ((Vec<Out>, Counts), u32) {
        let mut tr = Tracker::new();
        tr.trace();
        // Each distinct access set has its tag.
        let mut sets: Vec<&Vec<Acc>> = Vec::new();
        let mut repeated = 0;
        let mut out = Vec::new();
        let mut owed: Vec<Vec<Tuple>> = Vec::new();
        let send = |out: &mut Vec<Out>, owed: &mut Vec<Vec<Tuple>>, more: &[Tuple]| {
            let mut held: Vec<Tuple> = owed.drain(..).flatten().collect();
            held.extend_from_slice(more);
            out.push(Out::Host(held));
        };
        for (i, item) in items.iter().enumerate() {
            assert_eq!(tr.owed(), owed.len());
            match item {
                Item::Cmd(_) | Item::Own => {
                    let why = match item {
                        Item::Cmd(accs) => {
                            let at = sets.iter().position(|s| *s == accs).unwrap_or_else(|| {
                                sets.push(accs);
                                sets.len() - 1
                            });
                            let tag = [at, 7, 9];
                            if repeats && tr.repeat(tag) {
                                assert!(matches!(&items[i - 1], Item::Cmd(before) if before == accs), "a repeat of another command");
                                repeated += 1;
                                None
                            } else {
                                tr.work_tagged(accs, i as u32, usize::MAX, repeats.then_some(tag))
                            }
                        }
                        _ => tr.own_work(),
                    };
                    assert!(why.is_none() || !owed.is_empty(), "a send of nothing");
                    if why.is_some() {
                        if deaf {
                            owed.clear();
                        } else {
                            send(&mut out, &mut owed, &[]);
                        }
                    }
                    out.push(Out::Cmd(i));
                }
                Item::Call(class, tuples, texture) => {
                    match tr.barrier(*class, tuples) {
                        Decision::Nothing => assert_eq!(*class, CallClass::Empty),
                        Decision::Owe => {
                            assert_eq!(*class, CallClass::BufferOnly);
                            owed.push(tuples.clone());
                        }
                        Decision::SendNow { with_owed } => {
                            assert_eq!(with_owed as usize, owed.len());
                            send(&mut out, &mut owed, tuples);
                        }
                    }
                    if let Some(texture) = texture {
                        tr.layout_changed(*texture);
                    }
                }
                Item::Cut => {
                    assert_eq!(tr.cut(Why::Cut), !owed.is_empty());
                    if !owed.is_empty() {
                        send(&mut out, &mut owed, &[]);
                    }
                }
            }
        }
        assert_eq!(tr.cut(Why::ListEnd), !owed.is_empty());
        if !owed.is_empty() {
            send(&mut out, &mut owed, &[]);
        }
        // What the tracker was told, written as a trace and read back,
        // gives a fresh tracker the same counts.
        let events = tr.traced().expect("a traced tracker");
        assert!(!tr.tracing());
        let mut text = "draindiet trace 1\nframes 1\n".to_owned();
        super::super::trace::write_list(&mut text, &events);
        let trace = super::super::trace::parse(&text).expect("a trace");
        assert_eq!(trace.lists, [events]);
        let mut sends = 0;
        let replayed = super::super::trace::replay(&trace.lists[0], Default::default(), |_, _, _| sends += 1);
        assert_eq!(replayed, tr.counts);
        ((out, tr.counts), repeated)
    }

    /// Brute force. For every title barrier call K, every command X before
    /// it (and what ran before the list) and every command Y after it that
    /// conflict: the host stream has, between X and Y, a call holding each
    /// value of K (or a full barrier). An access to a texture whose layout
    /// change was sent between the two is finished there and does not
    /// count. Also: the commands keep their order, and the host is sent as
    /// many entries as the title stated. The first thing that fails.
    fn oracle(items: &[Item], out: &[Out]) -> Result<(), String> {
        let accs = |i: usize| -> Vec<Acc> {
            match &items[i] {
                Item::Cmd(accs) => accs.clone(),
                Item::Own => BLIND.to_vec(),
                _ => Vec::new(),
            }
        };
        // Where each command is in the host stream.
        let place = |i: usize| out.iter().position(|o| *o == Out::Cmd(i)).expect("every command is recorded") as isize;
        let commands: Vec<usize> = (0..items.len()).filter(|&i| matches!(items[i], Item::Cmd(_) | Item::Own)).collect();
        assert_eq!(out.iter().filter(|o| matches!(o, Out::Cmd(_))).count(), commands.len());
        let places: Vec<isize> = commands.iter().map(|&i| place(i)).collect();
        if !places.windows(2).all(|w| w[0] < w[1]) {
            return Err("the commands changed order".to_owned());
        }
        // (`x` none: what ran before the list, a write of everything.)
        let conflict = |x: Option<usize>, y: usize| -> bool {
            let before = x.map_or(vec![ALL_WRITE], &accs);
            let first = x.map_or(0, |x| x + 1);
            before.iter().any(|ax| {
                let finished = matches!(ax.res, Res::Texture(id, _)
                    if items[first..y].iter().any(|item| matches!(item, Item::Call(_, _, Some(t)) if *t == id)));
                !finished && accs(y).iter().any(|ay| ax.conflicts(*ay))
            })
        };
        for (k, item) in items.iter().enumerate() {
            let Item::Call(_, tuples, _) = item else { continue };
            let xs = std::iter::once(None).chain(commands.iter().filter(|&&x| x < k).map(|&x| Some(x)));
            for x in xs {
                for &y in commands.iter().filter(|&&y| y > k) {
                    if !conflict(x, y) {
                        continue;
                    }
                    let (from, to) = (x.map_or(-1, &place), place(y));
                    for tuple in tuples {
                        let held = out[(from + 1) as usize..to as usize]
                            .iter()
                            .any(|o| matches!(o, Out::Host(held) if held.contains(tuple) || held.contains(&Tuple::FULL)));
                        if !held {
                            return Err(format!("call {k} value {tuple:?}: not between command {x:?} and command {y}"));
                        }
                    }
                }
            }
        }
        let stated: usize = items.iter().map(|i| if let Item::Call(_, t, _) = i { t.len() } else { 0 }).sum();
        let held: usize = out.iter().map(|o| if let Out::Host(t) = o { t.len() } else { 0 }).sum();
        if stated != held {
            return Err(format!("{stated} entries stated, {held} sent"));
        }
        Ok(())
    }

    #[test]
    fn random_streams_keep_every_ordering_the_base_gives() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let (mut base, mut host, mut owed, mut alone) = (0u32, 0u32, 0u32, 0u32);
        for n in 0..4000 {
            let items = stream(&mut rng);
            let (out, counts) = run(&items, false);
            if let Err(e) = oracle(&items, &out) {
                panic!("stream {n}: {e}\n{items:#?}\n{out:#?}");
            }
            // The counts are the host stream's.
            let calls = out.iter().filter(|o| matches!(o, Out::Host(_))).count() as u32;
            assert_eq!(counts.host_calls(), calls, "stream {n}");
            assert_eq!(counts.buffer_only, counts.sent_alone + counts.joined, "stream {n}");
            assert!(calls <= counts.calls - counts.empty, "stream {n}: never more host calls than the base");
            base += counts.calls - counts.empty;
            host += calls;
            owed += counts.buffer_only;
            alone += counts.sends.iter().sum::<u32>();
        }
        println!("random streams: {base} host barrier calls in the base, {host} regrouped, {owed} calls owed");
        // The regrouping does save calls on such streams (this is not a
        // tracker that sends everything at once).
        assert!(host < base * 9 / 10, "{host} host calls against {base}");
        assert_eq!(base - host, owed - alone);
    }

    #[test]
    fn a_repeated_command_leaves_the_tracker_as_the_command_given_whole() {
        // The same streams with and without repeats: the same host stream
        // and the same counts, and repeats are taken.
        let mut rng = Rng(0x0123_4567_89AB_CDEF);
        let mut repeated = 0;
        for n in 0..1500 {
            let items = stream(&mut rng);
            let (with, took) = run_with(&items, false, true);
            let (without, none) = run_with(&items, false, false);
            assert_eq!(with, without, "stream {n}\n{items:#?}");
            assert_eq!(none, 0);
            repeated += took;
        }
        assert!(repeated > 1500, "{repeated} repeats taken");
    }

    #[test]
    fn a_command_is_repeated_only_right_behind_itself() {
        let mut tr = warm(&[t(0)]);
        let draw = [Acc::read(Res::Readable), Acc::write(Res::Texture(9, Tex::Target))];
        let (tag, other) = ([1, 2, 3], [1, 2, 4]);
        assert!(!tr.repeat(tag), "nothing before it");
        assert_eq!(tr.work_tagged(&draw, 5, usize::MAX, Some(tag)), None, "nothing owed");
        assert!(tr.repeat(tag) && tr.repeat(tag));
        assert!(!tr.repeat(other));
        assert_eq!((tr.counts.commands, tr.counts.exact), (4, 1), "the warm-up's write and three draws");
        // An owed call between: the command must be given whole, and it
        // meets A's write from the warm-up (a blind reader).
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert!(!tr.repeat(tag));
        assert_eq!(tr.work_tagged(&draw, 5, usize::MAX, Some(tag)), Some(Why::BlindReader));
        assert!(tr.repeat(tag));
        // The repeats' stamps are the accesses': a call owed behind them
        // has the draws' target write before it.
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::read(Res::Texture(9, Tex::Plain))], 6), Some(Why::Write));
        assert_eq!(tr.met(), 5);
        // Every other thing ends the run: another command, own work, a
        // cut, a layout change, a command with no tag.
        for end in 0..5 {
            assert_eq!(tr.work_tagged(&draw, 5, usize::MAX, Some(tag)), None);
            assert!(tr.repeat(tag));
            match end {
                0 => drop(tr.work(&[Acc::read(B)], 6)),
                1 => drop(tr.own_work()),
                2 => drop(tr.cut(Why::Cut)),
                3 => tr.layout_changed(9),
                _ => drop(tr.work_tagged(&draw, 5, usize::MAX, None)),
            }
            assert!(!tr.repeat(tag), "after end {end}");
        }
        // A command whose accesses a fold took cannot be repeated.
        let mut tr = warm(&[t(0)]);
        let mut i = 0;
        while tr.pend.len() < PEND_MOST - 1 {
            i += 1;
            tr.work(&[Acc::read(Res::Range(0x10_0000 + i * 16, 0x10_0008 + i * 16))], 2);
        }
        let folds = tr.counts.folds;
        tr.work_tagged(&draw, 5, usize::MAX, Some(tag));
        assert_eq!(tr.counts.folds, folds + 1);
        assert!(!tr.repeat(tag));
    }

    #[test]
    fn two_draws_into_one_target_set_pass_an_owed_call_and_a_reader_of_a_buffer_does_not() {
        let mut tr = warm(&[t(0)]);
        let draw = [Acc::read(Res::Readable), Acc::write(Res::Texture(8, Tex::Target)), Acc::write(Res::Texture(9, Tex::Target))];
        // (The warm-up wrote buffer A: the first draw reads every buffer.)
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&draw, 2), Some(Why::BlindReader));
        // Draw, owed call, draw: nothing between them needs the call.
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&draw, 2), None);
        assert_eq!(tr.owed(), 1);
        // A clear of the bound target is a use as a target too.
        assert_eq!(tr.work(&[Acc::write(Res::Texture(9, Tex::Target))], 3), None);
        // A compute that writes a buffer the draws read: it must not pass.
        assert_eq!(tr.work(&[Acc::write(B)], 4), Some(Why::BlindReader));
        // And a draw behind an owed call behind that write is sent before.
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&draw, 2), Some(Why::BlindReader));
        assert_eq!(tr.met(), 4);
        // A copy out of a target meets the write of it as a target.
        let mut tr = warm(&[t(0)]);
        assert_eq!(tr.work(&[Acc::write(Res::Texture(9, Tex::Target))], 3), None);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::read(Res::Texture(9, Tex::Plain)), Acc::write(C)], 5), Some(Why::Write));
        assert_eq!(tr.met(), 3);
    }

    #[test]
    fn a_tracker_not_traced_keeps_nothing_and_a_traced_one_keeps_what_it_is_told() {
        let mut tr = Tracker::new();
        let told = |tr: &mut Tracker| {
            tr.start();
            tr.note_extra(Event::Extra { named: vec![(1, 2)], textures: Vec::new(), wide: false });
            tr.barrier(CallClass::BufferOnly, &[t(0)]);
            tr.work_tagged(&[Acc::read(A)], 7, usize::MAX, Some([1, 2, 3]));
            assert!(tr.repeat([1, 2, 3]));
            assert!(!tr.repeat([1, 2, 4]));
            tr.own_work();
            tr.layout_changed(5);
            tr.restated(6);
            tr.work_kept(8);
            tr.apart();
            tr.barrier_within(CallClass::BufferOnly, &[t(1)], false);
            tr.barrier_within(CallClass::Empty, &[], false);
            tr.cut(Why::Cut);
        };
        told(&mut tr);
        assert!(!tr.tracing() && tr.traced().is_none());
        tr.trace();
        assert!(tr.tracing());
        told(&mut tr);
        assert_eq!(
            tr.traced().unwrap(),
            [
                Event::Start,
                Event::Extra { named: vec![(1, 2)], textures: Vec::new(), wide: false },
                Event::Call { class: CallClass::BufferOnly, tuples: vec![t(0)] },
                Event::Work { who: 7, record: usize::MAX, tag: Some([1, 2, 3]), accs: vec![Acc::read(A)] },
                Event::Repeat([1, 2, 3]),
                Event::Own,
                Event::LayoutChanged(5),
                Event::Restated(6),
                Event::Kept(8),
                Event::Apart,
                Event::Spent,
                Event::Call { class: CallClass::BufferOnly, tuples: vec![t(1)] },
                Event::Call { class: CallClass::Empty, tuples: Vec::new() },
                // (The cut's own restart is no reset of the list.)
                Event::Cut(Why::Cut),
            ]
        );
        assert!(!tr.tracing());
    }

    #[test]
    fn a_call_that_cannot_carry_the_owed_calls_has_them_sent_apart() {
        let mut tr = warm(&[t(0)]);
        tr.work(&[Acc::write(A)], 11);
        assert!(!tr.apart());
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert!(tr.apart());
        assert_eq!(tr.barrier(CallClass::Now(NowWhy::Sync), &[Tuple::FULL]), Decision::SendNow { with_owed: 0 });
        assert_eq!((tr.counts.sends[Why::Cut as usize], tr.counts.sent_alone, tr.counts.joined, tr.counts.host_calls()), (1, 1, 0, 3));
        // Not a cut: what ran before is not history again.
        assert_eq!(tr.counts.cuts, 0);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::read(B)], 12), None);
    }

    #[test]
    fn a_kept_program_is_blind_and_says_so() {
        let mut tr = warm(&[t(0)]);
        tr.work(&[Acc::write(A)], 11);
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        // An exact reader of B would pass; kept, it does not.
        assert_eq!(tr.work_kept(12), Some(Why::Keep));
        // (`warm` made a command of its own.)
        assert_eq!((tr.met(), tr.counts.sends[Why::Keep as usize], tr.counts.commands), (11, 1, 3));
        // And what comes behind an owed call meets it.
        assert_eq!(tr.barrier(CallClass::BufferOnly, &[t(0)]), OWE);
        assert_eq!(tr.work(&[Acc::read(B)], 13), Some(Why::BlindWriter));
        // Nothing owed: nothing sent.
        assert_eq!(tr.work_kept(12), None);
    }

    #[test]
    fn with_the_budget_used_up_a_buffer_only_call_goes_now_with_what_is_owed() {
        let mut tr = warm(&[t(0)]);
        assert_eq!(tr.barrier_within(CallClass::BufferOnly, &[t(0)], true), OWE);
        assert_eq!(tr.barrier_within(CallClass::BufferOnly, &[t(1)], false), Decision::SendNow { with_owed: 1 });
        assert_eq!((tr.owed(), tr.counts.sends[Why::Budget as usize], tr.counts.sent_alone), (0, 1, 2));
        assert_eq!(tr.barrier_within(CallClass::BufferOnly, &[t(1)], false), Decision::SendNow { with_owed: 0 });
        assert_eq!((tr.counts.sends[Why::Budget as usize], tr.counts.host_calls()), (2, 3));
        // The other classes are as they were.
        assert_eq!(tr.barrier_within(CallClass::Empty, &[], false), Decision::Nothing);
        assert_eq!(tr.barrier_within(CallClass::Now(NowWhy::Layout), &[], false), Decision::SendNow { with_owed: 0 });
        assert_eq!(tr.counts.sends[Why::Budget as usize], 2);
    }

    #[test]
    fn the_oracle_finds_a_regrouping_that_does_not_send() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let mut found = 0;
        for _ in 0..200 {
            let items = stream(&mut rng);
            let (out, _) = run(&items, true);
            found += u32::from(oracle(&items, &out).is_err());
        }
        assert!(found > 150, "{found} of 200 broken streams found");
    }

    #[test]
    fn the_oracle_finds_a_call_sent_one_command_late() {
        // W(A), K, R(A): K must be between. Sent behind R(A) it is not.
        let items = vec![
            Item::Call(CallClass::Now(NowWhy::Sync), vec![Tuple::FULL], None),
            Item::Cmd(vec![Acc::write(A)]),
            Item::Call(CallClass::BufferOnly, vec![t(0)], None),
            Item::Cmd(vec![Acc::read(A)]),
        ];
        let good = vec![Out::Host(vec![Tuple::FULL]), Out::Cmd(1), Out::Host(vec![t(0)]), Out::Cmd(3)];
        let late = vec![Out::Host(vec![Tuple::FULL]), Out::Cmd(1), Out::Cmd(3), Out::Host(vec![t(0)])];
        assert_eq!(run(&items, false).0, good);
        assert!(oracle(&items, &good).is_ok());
        assert!(oracle(&items, &late).is_err());
    }
}
