//! `larp shader-diff mesh`: a mesh program's mesh form against its vertex form
//! (`LARP_MESHVS`), without the game and without the graphics card.
//!
//! Both forms are made as compute probes (`larp_shader::emit::probe`): the same lowering,
//! with the stage's exports stored in a log. Both run on the software adapter in the same
//! seeded random world, as several groups, and the logs are compared here: for every
//! primitive of a group the vertex form must draw nothing exactly where the mesh form draws
//! nothing (no lane exports the primitive, or its word culls it), and else must write, for
//! each corner, every output the mesh form wrote for that corner's vertex, bit for bit, and
//! no other.
//!
//! The software adapter's waves are not the console's (it says which below). A program
//! whose first-lane reads take values shared in the console wave reads the same in any
//! narrower wave of neighbouring lanes, so its mesh form is run as it is (`--reference
//! native`). For any other program, whose vertex form has a companion pass, the mesh form
//! is run as the *broadcast* reference: each first-lane read takes what the first lane of
//! the console's wave that ran the read had there. That takes a first run in which every
//! read stores its operand, and then runs that take the first lanes' operands of the run
//! before, until they stay (`Refer::logs`).
//!
//! The worlds are random: this shows that the two forms compute the same from the same
//! bytes, not that a picture is right.
//!
//! Both probes hold what a random world would leave undefined (`probe`'s head): a load from
//! a title buffer reads inside the world's buffer, and a texture taken from a heap slot
//! that is no constant is read from a held slot, where a texture of its kind is put here.
//!
//! `--flip` is the harness's check of itself (the vertex form run as the opposite corner
//! must differ). `--own` replaces the mesh form's first-lane reads by their operands: a
//! program that differs without it and not with it differs in a first-lane read.

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use larp_shader::emit::{Classes, FirstLane, HostShader, LaneClass, VertexOptions};
use larp_shader::emit::validator::Validator;
use larp_shader::emit::probe::{
    self, HEADER_BYTES, LOG_SLOT, NAN_BLOCK, PRIM_BYTES, PRIM_CULLED, PRIM_LIVE, PRIM_NONE, Probe, ProbeLayout, ProbeShader, WRITTEN,
};

use super::warp::Warp;
use super::world::{self, Logs, ResKind, World};
use super::{apply_settings, dxtext, plan};

/// The group numbers a program runs as, each seed, unless told otherwise: the first, the
/// second, and the last of one and of two bytes (the program multiplies them by its stride
/// itself).
pub const GROUPS: [u32; 4] = [0, 1, 255, 65_535];
/// The group numbers of the second try, for a program whose run with the first set lost the
/// device: a root view has no bounds on the software adapter, and a program that reads one
/// at a place made of the group number reads past the world's buffers there.
pub const NEAR_GROUPS: [u32; 3] = [0, 1, 2];

#[derive(clap::Args, Clone)]
pub struct MeshArgs {
    /// The folder of the containers (`<hash>.cdxil`).
    pub containers: PathBuf,
    /// The programs: a file of container hashes, one a line.
    #[arg(long)]
    pub list: PathBuf,
    /// The group numbers a program runs as (default 0,1,255,65535; a program that loses the
    /// device with them is run again as 0,1,2).
    #[arg(long, value_delimiter = ',')]
    pub groups: Vec<u32>,
    /// Worlds a program runs in.
    #[arg(long, default_value_t = 2)]
    pub seeds: u64,
    /// Worker processes.
    #[arg(long, default_value_t = 4)]
    pub jobs: usize,
    /// Seconds a program may take.
    #[arg(long, default_value_t = 180)]
    pub timeout: u64,
    /// Write one line per program here.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Print only the summary and the programs that differ.
    #[arg(long)]
    pub quiet: bool,
    /// The harness's own check: the vertex form runs as the vertex of the opposite corner,
    /// so every program with a live primitive of different corners must differ.
    #[arg(long)]
    pub flip: bool,
    /// The mesh form's first-lane reads take their own lane's value: a program that differs
    /// without this and is the same with it differs in a first-lane read.
    #[arg(long)]
    pub own: bool,
    /// The classes that get a vertex form: `a`, `ab` or `abc` (`LARP_MESHVS_CLASS`).
    #[arg(long, default_value = "ab")]
    pub classes: String,
    /// The wave of the companion pass: `console` or `host` (`LARP_MESHVS_FIRST`).
    #[arg(long, default_value = "console")]
    pub first: String,
    /// Vertices past the group's primitive count leave first (`LARP_MESHVS_EARLY`).
    #[arg(long)]
    pub early: bool,
    /// Loops left with nothing but their counting go (`LARP_MESHVS_TRIM`).
    #[arg(long)]
    pub trim: bool,
    /// The form of an indexed draw (`LARP_MESHVS_INDEXED`): the vertex form runs once for each
    /// lane of the group, and each corner takes the lane its primitive's word names, as the
    /// draw's index data does.
    #[arg(long)]
    pub indexed: bool,
    /// What the vertex form is compared with: `native` (the mesh form as the adapter runs
    /// it, its waves the adapter's), `broadcast` (the mesh form with every first-lane read
    /// taking what the first lane of the thread's wave has, in two runs), or `auto`:
    /// `native` for a program whose reads take values shared in the wave, else `broadcast`.
    #[arg(long, default_value = "auto")]
    pub reference: String,
    /// The bits of the wave of the `broadcast` reference (default: the companion's, or the
    /// console wave's for a program without one).
    #[arg(long)]
    pub reference_bits: Option<u32>,
    /// (internal) run the list in this process and print result lines.
    #[arg(long, hide = true)]
    pub worker: bool,
}

/// What the vertex form is compared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Reference {
    #[default]
    Auto,
    Native,
    Broadcast,
}

/// How a program is run ([`run_one`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct How {
    pub flip: bool,
    pub own: bool,
    pub options: VertexOptions,
    pub reference: Reference,
    pub reference_bits: Option<u32>,
}

impl MeshArgs {
    fn how(&self) -> Result<How> {
        let classes = match self.classes.as_str() {
            "a" => Classes::A,
            "ab" => Classes::Ab,
            "abc" => Classes::Abc,
            other => anyhow::bail!("--classes {other}: a, ab or abc"),
        };
        let first = match self.first.as_str() {
            "console" => FirstLane::Console,
            "host" => FirstLane::Host,
            other => anyhow::bail!("--first {other}: console or host"),
        };
        let reference = match self.reference.as_str() {
            "auto" => Reference::Auto,
            "native" => Reference::Native,
            "broadcast" => Reference::Broadcast,
            other => anyhow::bail!("--reference {other}: auto, native or broadcast"),
        };
        anyhow::ensure!(!(self.own && reference == Reference::Broadcast), "--own is of the native reference");
        Ok(How { flip: self.flip, own: self.own, options: VertexOptions { classes, first, early: self.early, trim: self.trim, indexed: self.indexed }, reference, reference_bits: self.reference_bits })
    }
}

// ---------------------------------------------------------------------------------------------
// The logs compared

/// What a comparison counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Primitives both forms draw.
    pub live: u64,
    /// Of those, with three different vertices.
    pub distinct: u64,
    /// Primitives a lane exports and its word culls, drawn by neither form.
    pub culled: u64,
    /// Primitives no lane exports, drawn by neither form.
    pub none: u64,
    /// Corners of live primitives whose vertex got no position in the mesh form (the vertex
    /// form draws no such corner).
    pub unplaced: u64,
    /// Output components compared, bit for bit.
    pub values: u64,
    /// Runs the broadcast reference took beyond its two, until every first-lane read took
    /// what the first lane that ran it had (summed over the worlds).
    pub rounds: u64,
    /// Old form against new (`LARP_DIFF_LANE_LOOP`): words that are no number in both logs
    /// with different bits (which operand's bits such a value takes is the adapter's choice).
    pub nans: u64,
}

impl Counts {
    fn add(&mut self, o: &Counts) {
        self.live += o.live;
        self.distinct += o.distinct;
        self.culled += o.culled;
        self.none += o.none;
        self.unplaced += o.unplaced;
        self.values += o.values;
        self.rounds += o.rounds;
        self.nans += o.nans;
    }
}

impl std::fmt::Display for Counts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "live={} distinct={} culled={} none={} unplaced={} values={} rounds={}",
            self.live, self.distinct, self.culled, self.none, self.unplaced, self.values, self.rounds
        )?;
        if self.nans != 0 {
            write!(f, " nans={}", self.nans)?;
        }
        Ok(())
    }
}

/// The first difference of two logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    pub primitive: u32,
    /// The corner and the output (element, column), where the difference is in a value.
    pub corner: Option<u32>,
    pub output: Option<(u32, u32)>,
    pub what: String,
}

fn word(log: &[u8], at: usize) -> u32 {
    log.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
}

/// The log an indexed draw of the group would leave, a record for each corner of each
/// primitive as [`compare`] reads them, from the log of the indexed form, a record for each
/// lane: a corner's record is that of the lane the mesh form's primitive names; a primitive
/// that is not drawn, or names a lane past the mesh form's vertices, has no index data.
fn indexed_draw(mesh: &ProbeLayout, vertex: &ProbeLayout, mesh_log: &[u8], vertex_log: &[u8]) -> Vec<u8> {
    let record = mesh.slots as usize * 8;
    let at = |v: usize| vertex.vertices_at as usize + v * record;
    let mut log = vertex_log.to_vec();
    for p in 0..vertex.vertices / 3 {
        let word_at = (mesh.prims_at + p * PRIM_BYTES) as usize;
        let live = p < mesh.prims && word(mesh_log, word_at + 12) == PRIM_LIVE;
        for c in 0..3 {
            let lane = if live { word(mesh_log, word_at + 4 * c) } else { u32::MAX };
            let to = at(3 * p as usize + c);
            if lane < mesh.vertices.min(vertex.vertices) {
                log[to..to + record].copy_from_slice(&vertex_log[at(lane as usize)..][..record]);
            } else {
                let state = to + 8 * 8 * mesh.position as usize + 4;
                log[state..state + 4].copy_from_slice(&NAN_BLOCK.to_le_bytes());
            }
        }
    }
    log
}

/// The mesh probe's log against the vertex probe's, for one group.
pub fn compare(mesh: &ProbeLayout, vertex: &ProbeLayout, mesh_log: &[u8], vertex_log: &[u8]) -> Result<Counts, Difference> {
    let differ = |primitive: u32, corner: Option<u32>, output: Option<(u32, u32)>, what: String| Difference { primitive, corner, output, what };
    if mesh.outputs != vertex.outputs || mesh.position != vertex.position || mesh.slots != vertex.slots {
        return Err(differ(0, None, None, "the two forms declare different outputs".into()));
    }
    let slots = mesh.slots as usize;
    // (value, state) of a slot of a vertex record
    let slot = |l: &ProbeLayout, log: &[u8], v: u32, s: usize| {
        let at = l.vertices_at as usize + (v as usize * slots + s) * 8;
        (word(log, at), word(log, at + 4))
    };
    let position = 8 * mesh.position as usize;
    let position_cols = mesh.outputs[mesh.position as usize].cols as usize;
    let name = |s: usize| {
        let o = &mesh.outputs[s / 8];
        format!("{}{} column {}", o.name, o.index, s % 8)
    };
    let mut n = Counts::default();
    let drawn = vertex.vertices / 3;
    for p in 0..mesh.prims.max(drawn) {
        let (indices, state) = if p < mesh.prims {
            let at = (mesh.prims_at + p * PRIM_BYTES) as usize;
            ([0, 4, 8].map(|k| word(mesh_log, at + k)), word(mesh_log, at + 12))
        } else {
            ([0; 3], PRIM_NONE)
        };
        // a corner the vertex form does not draw: its position came from the NaN block
        let dead = |c: u32| p >= drawn || slot(vertex, vertex_log, 3 * p + c, position).1 == NAN_BLOCK;
        match state {
            PRIM_NONE | PRIM_CULLED => {
                if indices != [0; 3] {
                    return Err(differ(p, None, None, format!("the mesh form's primitive is not drawn and has indices {indices:?}")));
                }
                if let Some(c) = (0..3).find(|&c| !dead(c)) {
                    let why = if state == PRIM_NONE { "no lane exports" } else { "its word culls" };
                    return Err(differ(p, Some(c), None, format!("the vertex form draws a primitive the mesh form does not ({why})")));
                }
                if state == PRIM_NONE { n.none += 1 } else { n.culled += 1 }
            }
            PRIM_LIVE => {
                if p >= drawn {
                    return Err(differ(p, None, None, "the mesh form draws a primitive past the vertex form's vertices".into()));
                }
                n.live += 1;
                n.distinct += u64::from(indices[0] != indices[1] && indices[1] != indices[2] && indices[0] != indices[2]);
                for c in 0..3u32 {
                    let (i, v) = (indices[c as usize], 3 * p + c);
                    if i >= mesh.vertices {
                        return Err(differ(p, Some(c), None, format!("the mesh form's index {i} is past its vertices")));
                    }
                    if dead(c) {
                        if (0..position_cols).any(|k| slot(mesh, mesh_log, i, position + k).1 != 0) {
                            return Err(differ(p, Some(c), None, format!("the vertex form draws no corner where the mesh form's vertex {i} has a position")));
                        }
                        n.unplaced += 1;
                        continue;
                    }
                    for s in 0..slots {
                        let ((mv, mw), (vv, vw)) = (slot(mesh, mesh_log, i, s), slot(vertex, vertex_log, v, s));
                        let output = Some(((s / 8) as u32, (s % 8) as u32));
                        if mw > WRITTEN || vw > WRITTEN {
                            return Err(differ(p, Some(c), output, format!("{}: a state of {mw} against {vw}", name(s))));
                        }
                        if mw != vw {
                            let (yes, no) = if mw == WRITTEN { ("mesh", "vertex") } else { ("vertex", "mesh") };
                            return Err(differ(p, Some(c), output, format!("{}: written by the {yes} form (vertex {i}) and not by the {no} form", name(s))));
                        }
                        if mw == WRITTEN {
                            if mv != vv {
                                return Err(differ(
                                    p,
                                    Some(c),
                                    output,
                                    format!("{}: {mv:#010x} ({}) in the mesh form (vertex {i}), {vv:#010x} ({}) in the vertex form", name(s), f32::from_bits(mv), f32::from_bits(vv)),
                                ));
                            }
                            n.values += 1;
                        }
                    }
                }
            }
            other => return Err(differ(p, None, None, format!("the mesh form's primitive has state {other}"))),
        }
    }
    Ok(n)
}

/// `LARP_DIFF_LANE_LOOP=1` or `=2` (a tool's switch): see [`run_one`].
fn lane_loop_mode() -> Option<larp_shader::emit::LaneLoopStages> {
    static ON: std::sync::OnceLock<Option<larp_shader::emit::LaneLoopStages>> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let mesh2 = match std::env::var("LARP_DIFF_LANE_LOOP").ok()?.trim() {
            "1" => false,
            "2" => true,
            _ => return None,
        };
        Some(larp_shader::emit::LaneLoopStages { mesh: true, mesh2, compute: false })
    })
}

/// Two logs of the mesh form: the same bytes, or the first word that differs. The counts
/// are the live primitives and the words that hold something.
fn same_logs(mesh: &ProbeLayout, a: &[u8], b: &[u8]) -> Result<Counts, Difference> {
    // (a value that is no number: all bits of the exponent and some of the fraction)
    let nan = |w: u32| w & 0x7f80_0000 == 0x7f80_0000 && w & 0x007f_ffff != 0;
    let differs = |k: &usize| word(a, 4 * k) != word(b, 4 * k);
    let words = a.len().min(b.len()) / 4;
    if let Some(at) = (0..words).filter(differs).find(|&k| !(nan(word(a, 4 * k)) && nan(word(b, 4 * k)))) {
        return Err(Difference {
            primitive: 0,
            corner: None,
            output: None,
            what: format!("word {at} of the log: {:#010x} without the pass, {:#010x} with it", word(a, 4 * at), word(b, 4 * at)),
        });
    }
    let mut n = Counts { nans: (0..words).filter(differs).count() as u64, ..Counts::default() };
    for p in 0..mesh.prims {
        n.live += u64::from(word(a, (mesh.prims_at + p * PRIM_BYTES) as usize + 12) == PRIM_LIVE);
    }
    n.values = (0..a.len() / 4).filter(|&k| word(a, 4 * k) != 0).count() as u64;
    Ok(n)
}

/// `LARP_DIFF_TALLY=1` (a tool's switch): a program that differs is run to its last world and
/// its differences are counted by kind ([`Tally`]), in place of stopping at the first.
fn tally_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_DIFF_TALLY").is_ok_and(|v| v == "1"))
}

/// The differences of the groups that differ, by kind.
#[derive(Default)]
struct Tally {
    first: Option<String>,
    groups: u64,
    /// Primitives both forms draw, and of those the ones with every value the same.
    both: u64,
    both_same: u64,
    /// Corners of those whose position differs, and whose other outputs alone differ.
    position: u64,
    other: u64,
    /// Corners the vertex form does not draw where the mesh form has a position.
    corner_missing: u64,
    /// Primitives the vertex form alone draws (no lane exports them; their word culls
    /// them), and of all those: a position that is no number, all corners outside one
    /// side of the view, no area, and the rest (a rasteriser may draw them).
    only_none: u64,
    only_culled: u64,
    only_nan: u64,
    only_outside: u64,
    only_flat: u64,
    only_drawable: u64,
    /// Primitives the mesh form alone draws.
    mesh_only: u64,
    /// Outputs that differ, by name.
    names: std::collections::BTreeMap<String, u64>,
}

impl Tally {
    fn add(&mut self, mesh: &ProbeLayout, vertex: &ProbeLayout, mesh_log: &[u8], vertex_log: &[u8]) {
        if mesh.outputs != vertex.outputs || mesh.position != vertex.position || mesh.slots != vertex.slots {
            return;
        }
        self.groups += 1;
        let slots = mesh.slots as usize;
        let slot = |l: &ProbeLayout, log: &[u8], v: u32, s: usize| {
            let at = l.vertices_at as usize + (v as usize * slots + s) * 8;
            (word(log, at), word(log, at + 4))
        };
        let position = 8 * mesh.position as usize;
        let drawn = vertex.vertices / 3;
        for p in 0..mesh.prims.max(drawn) {
            let state = if p < mesh.prims { word(mesh_log, (mesh.prims_at + p * PRIM_BYTES) as usize + 12) } else { PRIM_NONE };
            let indices = if p < mesh.prims { [0, 4, 8].map(|k| word(mesh_log, (mesh.prims_at + p * PRIM_BYTES) as usize + k)) } else { [0; 3] };
            let dead = |c: u32| p >= drawn || slot(vertex, vertex_log, 3 * p + c, position).1 == NAN_BLOCK;
            if state != PRIM_LIVE {
                if (0..3).all(dead) {
                    continue;
                }
                if state == PRIM_NONE { self.only_none += 1 } else { self.only_culled += 1 }
                let at = |c: u32| [0, 1, 2, 3].map(|k| f32::from_bits(slot(vertex, vertex_log, 3 * p + c, position + k).0));
                let v = [at(0), at(1), at(2)];
                let outside = |f: &dyn Fn(&[f32; 4]) -> bool| v.iter().all(f);
                if (0..3).any(dead) || v.iter().flatten().any(|x| !x.is_finite()) {
                    self.only_nan += 1;
                } else if outside(&|a| a[3] <= 0.0) || outside(&|a| a[0] < -a[3]) || outside(&|a| a[0] > a[3]) || outside(&|a| a[1] < -a[3]) || outside(&|a| a[1] > a[3]) || outside(&|a| a[2] < 0.0) || outside(&|a| a[2] > a[3]) {
                    self.only_outside += 1;
                } else {
                    let ndc = |a: &[f32; 4]| [f64::from(a[0]) / f64::from(a[3]), f64::from(a[1]) / f64::from(a[3])];
                    let (a, b, c) = (ndc(&v[0]), ndc(&v[1]), ndc(&v[2]));
                    let area = (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1]);
                    if v.iter().all(|a| a[3] > 0.0) && area == 0.0 { self.only_flat += 1 } else { self.only_drawable += 1 }
                }
                continue;
            }
            if p >= drawn {
                self.mesh_only += 1;
                continue;
            }
            self.both += 1;
            let mut same = true;
            for c in 0..3u32 {
                let (i, v) = (indices[c as usize], 3 * p + c);
                if i >= mesh.vertices {
                    continue;
                }
                if dead(c) {
                    if (0..4).any(|k| slot(mesh, mesh_log, i, position + k).1 != 0) {
                        self.corner_missing += 1;
                        same = false;
                    }
                    continue;
                }
                let (mut pos, mut other) = (false, false);
                for s in 0..slots {
                    if slot(mesh, mesh_log, i, s) != slot(vertex, vertex_log, v, s) {
                        if s / 8 == mesh.position as usize { pos = true } else { other = true }
                        let o = &mesh.outputs[s / 8];
                        *self.names.entry(format!("{}{}", o.name, o.index)).or_default() += 1;
                    }
                }
                self.position += u64::from(pos);
                self.other += u64::from(other && !pos);
                same &= !pos && !other;
            }
            self.both_same += u64::from(same);
        }
    }

    fn text(&self) -> String {
        let names = self.names.iter().map(|(n, k)| format!("{n}:{k}")).collect::<Vec<_>>().join(",");
        format!(
            "tally groups={} both={} both_same={} corners_position={} corners_other_only={} corners_missing={} vertex_only_none={} vertex_only_culled={} of_those_nan={} outside={} flat={} drawable={} mesh_only={} outputs={names}",
            self.groups, self.both, self.both_same, self.position, self.other, self.corner_missing, self.only_none, self.only_culled, self.only_nan, self.only_outside, self.only_flat, self.only_drawable, self.mesh_only
        )
    }
}

// ---------------------------------------------------------------------------------------------
// One program

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Every primitive of every group of every seed is the same in both forms.
    Same,
    Differ,
    /// The program has no vertex form (why): nothing to compare.
    Refused,
    /// Could not be run (why).
    Blocked,
}

impl Verdict {
    fn word(self) -> &'static str {
        match self {
            Verdict::Same => "same",
            Verdict::Differ => "differ",
            Verdict::Refused => "refused",
            Verdict::Blocked => "blocked",
        }
    }
}

pub struct Outcome {
    pub verdict: Verdict,
    pub detail: String,
}

fn outcome(verdict: Verdict, detail: impl Into<String>) -> Outcome {
    Outcome { verdict, detail: detail.into() }
}

fn same_interface(a: &HostShader, b: &HostShader) -> Result<(), &'static str> {
    macro_rules! chk {
        ($($f:ident),*) => {
            $(if a.$f != b.$f {
                return Err(stringify!($f));
            })*
        };
    }
    chk!(user_data, samplers, root_cbvs, table_cbvs, root_srvs, root_uavs, slot_views);
    Ok(())
}

/// The world's log buffer made for `layout`: one log for each group, zeros but for the
/// group's number, and the dispatch the probe wants.
fn set_logs(w: &mut World, layout: &ProbeLayout, groups: &[u32], more: &[(usize, u32)]) -> Result<(), String> {
    let r = w.root_uav.iter().find(|x| x.0 == LOG_SLOT).ok_or("the world has no log")?.1;
    let bytes = layout.bytes as usize;
    let res = &mut w.resources[r];
    res.kind = ResKind::Buffer { bytes: bytes * groups.len() };
    res.zero = true;
    res.patch = groups.iter().enumerate().map(|(k, &g)| (k * bytes, g)).chain(more.iter().copied()).collect();
    w.logs = Some(Logs { slot: LOG_SLOT, bytes: bytes as u64, count: groups.len() as u32 });
    w.dispatch = [layout.groups, 1, 1];
    w.mesh_words = true;
    Ok(())
}

/// Runs `p` in `w` and returns its logs, one for each group. `more`: dwords of the logs set
/// before the run (byte offset in all the logs, value).
fn logs(warp: &Warp, w: &mut World, p: &ProbeShader, made: &world::Prepared, groups: &[u32], more: &[(usize, u32)], seconds: u64) -> Result<Vec<u8>, String> {
    set_logs(w, &p.layout, groups, more)?;
    let out = world::execute(warp, w, &p.shader, made, seconds, None)?;
    let name = format!("root uav u{LOG_SLOT}");
    let log = out.parts.into_iter().find(|x| x.0 == name).ok_or("no log came back")?.1;
    // (the program never writes the head of a log: the group it was given is still there)
    if groups.iter().enumerate().any(|(k, &g)| word(&log, k * p.layout.bytes as usize) != g) || p.layout.bytes < HEADER_BYTES {
        return Err("a log lost its group number".into());
    }
    Ok(log)
}

/// The mesh form of a program as the reference it is compared with: one probe, or the two
/// of the broadcast reference ([`Probe::MeshFirsts`] before [`Probe::MeshBroadcast`]).
struct Refer {
    firsts: Option<(ProbeShader, world::Prepared)>,
    mesh: (ProbeShader, world::Prepared),
    /// The bits of the broadcast reference's wave.
    bits: u32,
}

/// What each first-lane read gives each wave, from the operands the lanes stored in `log`
/// (the logs of all groups, `bytes` each): the operand of the lowest lane of the wave that
/// stored one, as dwords to set in the next run's logs (byte offset, value).
fn first_lanes(l: &ProbeLayout, log: &[u8], groups: usize, bits: u32) -> Vec<(usize, u32)> {
    let (bytes, wave) = (l.bytes as usize, 1u32.checked_shl(bits).unwrap_or(u32::MAX).max(1));
    let mut set = Vec::new();
    for g in 0..groups {
        for k in 0..l.reads {
            for first in (0..l.threads).step_by(wave as usize) {
                let ran = (first..l.threads.min(first.saturating_add(wave))).find(|&t| word(log, g * bytes + l.operand_at(k, t) as usize + 4) == WRITTEN);
                if let Some(t) = ran {
                    let at = g * bytes + l.first_at(k, first) as usize;
                    set.push((at, word(log, g * bytes + l.operand_at(k, t) as usize)));
                    set.push((at + 4, WRITTEN));
                }
            }
        }
    }
    set
}

impl Refer {
    /// The reference's logs, one for each group, and how many more runs the broadcast
    /// reference took than the two it always takes.
    fn logs(&self, warp: &Warp, w: &mut World, groups: &[u32], seconds: u64) -> Result<(Vec<u8>, u64), String> {
        let (mesh, made) = &self.mesh;
        let Some((firsts, made_firsts)) = &self.firsts else {
            return Ok((logs(warp, w, mesh, made, groups, &[], seconds)?, 0));
        };
        let (lf, lm) = (&firsts.layout, &mesh.layout);
        if (lf.reads, lf.threads, lf.firsts_at, lf.bytes) != (lm.reads, lm.threads, lm.firsts_at, lm.bytes) {
            return Err("the two probes of the reference count different first-lane reads".into());
        }
        let first = logs(warp, w, firsts, made_firsts, groups, &[], seconds).map_err(|e| format!("firsts: {e}"))?;
        let mut given = first_lanes(lf, &first, groups.len(), self.bits);
        // a read's first lane may change with what the reads before it give: until it stays
        for round in 0..=u64::from(lm.reads) + 1 {
            let log = logs(warp, w, mesh, made, groups, &given, seconds)?;
            let next = first_lanes(lm, &log, groups.len(), self.bits);
            if next == given {
                return Ok((log, round));
            }
            given = next;
        }
        Err("the broadcast reference does not settle (a first-lane read in a loop)".into())
    }
}

/// The reference and the vertex probe of the container `bytes` in `seeds` worlds. With a
/// validator, a probe that is no valid DXIL is not run.
pub fn run_one(warp: &Warp, mut validator: Option<&mut Validator>, hash: &str, bytes: &[u8], groups: &[u32], seeds: u64, how: How, seconds: u64) -> Outcome {
    // `LARP_DIFF_LANE_LOOP=1`: in place of the vertex form, the mesh form translated with
    // `LARP_SHADER_LANE_LOOP=mesh` (`=2`: `mesh2`), against the mesh form without it
    // (`--reference native`): the two logs must be the same bytes.
    let loops = lane_loop_mode();
    let made = if let Some(mesh_on) = loops {
        larp_shader::emit::with_lane_loop(mesh_on, || probe::translate_probe(bytes, Probe::Mesh, how.options))
    } else {
        probe::translate_probe(bytes, Probe::Vertex { flip: how.flip }, how.options)
    };
    let loops = loops.is_some();
    let vertex = match made {
        Ok(p) => p,
        Err(e) => return outcome(Verdict::Refused, e.to_string()),
    };
    let broadcast = match how.reference {
        Reference::Native => false,
        Reference::Broadcast => true,
        Reference::Auto => vertex.class != LaneClass::Plain,
    };
    let bits = how.reference_bits.or(vertex.companion).unwrap_or(vertex.wave_bits);
    let mut probes: Vec<(&str, ProbeShader)> = Vec::new();
    let kinds: &[(&str, Probe)] = if broadcast {
        &[("firsts", Probe::MeshFirsts), ("mesh", Probe::MeshBroadcast { bits })]
    } else if how.own {
        &[("mesh", Probe::MeshOwn)]
    } else {
        &[("mesh", Probe::Mesh)]
    };
    for &(name, kind) in kinds {
        let made = if loops {
            larp_shader::emit::with_lane_loop(Default::default(), || probe::translate_probe(bytes, kind, how.options))
        } else {
            probe::translate_probe(bytes, kind, how.options)
        };
        match made {
            Ok(p) => probes.push((name, p)),
            Err(e) => return outcome(Verdict::Blocked, format!("no {name} probe: {e}")),
        }
    }
    if let Some(v) = validator.as_deref_mut() {
        for (name, p) in probes.iter().map(|(n, p)| (*n, p)).chain([("vertex", &vertex)]) {
            if let Err(e) = v.validate(&mut p.shader.dxil.clone()) {
                return outcome(Verdict::Blocked, format!("the {name} probe is no valid DXIL: {}", e.lines().next().unwrap_or("")));
            }
        }
    }
    let mut listings = Vec::new();
    let mut prepared = Vec::new();
    for (name, p) in probes.iter().map(|(n, p)| (*n, p)).chain([("vertex", &vertex)]) {
        if let Err(f) = same_interface(&probes[0].1.shader, &p.shader) {
            return outcome(Verdict::Blocked, format!("the {name} probe's bindings differ in {f}"));
        }
        match dxtext::disassemble(&p.shader.dxil) {
            Ok(l) => listings.push(l),
            Err(e) => return outcome(Verdict::Blocked, format!("disassembly: {e}")),
        }
        match world::prepare(warp, &p.shader, &p.shader.dxil) {
            Ok(m) => prepared.push(m),
            Err(e) => return outcome(Verdict::Blocked, format!("{e} {}", warp.messages())),
        }
    }
    let pv = prepared.pop().expect("the vertex probe");
    let mut made = probes.into_iter().zip(prepared).map(|((_, p), m)| (p, m));
    let refer = match (made.next(), made.next()) {
        (Some(firsts), Some(mesh)) => Refer { firsts: Some(firsts), mesh, bits },
        (Some(mesh), None) => Refer { firsts: None, mesh, bits },
        _ => unreachable!("one or two probes of the mesh form"),
    };
    let mesh = &refer.mesh.0;
    let samplers = plan::sampler_slots(bytes, &mesh.shader);
    let mut total = Counts::default();
    let mut unstable = 0;
    let mut tally = Tally::default();
    for seed in 1..=seeds {
        let mut rng = plan::Rng::new(plan::hash_str(hash) ^ seed);
        let up = plan::plan(&mesh.shader, &samplers, &mut rng);
        let ud = up.map(&mesh.shader);
        let analyses: Vec<_> = listings.iter().map(|l| dxtext::analyze(l, &ud)).collect();
        let mut w = match world::build(hash, seed, &mesh.shader, &up, &analyses.iter().collect::<Vec<_>>()) {
            Ok(w) => w,
            Err(e) => return outcome(Verdict::Blocked, e),
        };
        if mesh.layout.held_textures != vertex.layout.held_textures {
            return outcome(Verdict::Blocked, "the two forms hold different textures");
        }
        if let Err(e) = world::hold_textures(&mut w, hash, seed, &mesh.layout.held_textures) {
            return outcome(Verdict::Blocked, format!("held textures: {e}"));
        }
        let run = |w: &mut World| {
            let (m, rounds) = refer.logs(warp, w, groups, seconds).map_err(|e| format!("mesh probe: {e}"))?;
            let v = logs(warp, w, &vertex, &pv, groups, &[], seconds).map_err(|e| format!("vertex probe: {e}"))?;
            Ok::<_, String>((m, v, rounds))
        };
        let (log_m, log_v, rounds) = match run(&mut w) {
            Ok(x) => x,
            Err(e) => return outcome(Verdict::Blocked, format!("{e} {}", warp.messages())),
        };
        total.rounds += rounds;
        let (bm, bv) = (mesh.layout.bytes as usize, vertex.layout.bytes as usize);
        for (k, &group) in groups.iter().enumerate() {
            let (gm, gv) = (&log_m[k * bm..(k + 1) * bm], &log_v[k * bv..(k + 1) * bv]);
            let drawn = if how.options.indexed && !loops { indexed_draw(&mesh.layout, &vertex.layout, gm, gv) } else { Vec::new() };
            let gv = if drawn.is_empty() { gv } else { &drawn[..] };
            let compared = if loops { same_logs(&mesh.layout, gm, gv) } else { compare(&mesh.layout, &vertex.layout, gm, gv) };
            match compared {
                Ok(n) => total.add(&n),
                Err(d) => {
                    // a difference that a second run of one form does not repeat is the
                    // world's (a read past a buffer), not the forms'
                    if let Ok((m2, v2, _)) = run(&mut w)
                        && (m2 != log_m || v2 != log_v)
                    {
                        unstable += 1;
                        continue;
                    }
                    if tally_on() && !loops {
                        tally.add(&mesh.layout, &vertex.layout, gm, gv);
                        tally.first.get_or_insert_with(|| format!("seed {seed}, group {group}, primitive {}: {}", d.primitive, d.what));
                        continue;
                    }
                    let corner = d.corner.map_or(String::new(), |c| format!(", corner {c}"));
                    let row = d.output.map_or(String::new(), |(id, col)| format!(", output {id} column {col}"));
                    return outcome(Verdict::Differ, format!("seed {seed}, group {group}, primitive {}{corner}{row}: {} [{total}]", d.primitive, d.what));
                }
            }
        }
    }
    if let Some(first) = &tally.first {
        return outcome(Verdict::Differ, format!("{} first: {first} [{total}]", tally.text()));
    }
    let note = if unstable > 0 { format!(" unstable={unstable}") } else { String::new() };
    let refer = if broadcast { format!(" reference=broadcast{bits}") } else { String::new() };
    outcome(Verdict::Same, format!("{total} groups={}{note}{refer} class={}", groups.iter().map(u32::to_string).collect::<Vec<_>>().join("+"), vertex.class.letter()))
}

// ---------------------------------------------------------------------------------------------
// The worker and the sweep

fn container(dir: &Path, hash: &str) -> PathBuf {
    dir.join(format!("{hash}.cdxil"))
}

fn read_list(list: &Path) -> Result<Vec<String>> {
    let text = std::fs::read_to_string(list).with_context(|| list.display().to_string())?;
    Ok(text.lines().map(|l| l.split_whitespace().next().unwrap_or("").to_owned()).filter(|l| !l.is_empty() && !l.starts_with('#')).collect())
}

/// What one probe may wait for the adapter: 60 s, or a third of a program's time where
/// `--timeout` gives it more than 180 s (slow compiles on the software adapter).
fn probe_seconds(timeout: u64) -> u64 {
    (timeout / 3).max(timeout.min(60))
}

/// Prints `CAPS`, then `START <hash>` and `RESULT <hash> <verdict> <detail>` lines.
fn work(args: &MeshArgs) -> Result<()> {
    apply_settings();
    let warp = Warp::new().map_err(anyhow::Error::msg)?;
    println!("CAPS\t{}\t{}\t{}", warp.caps.wave_min, warp.caps.wave_max, warp.caps.adapter);
    let mut validator = Validator::default_path().and_then(|p| Validator::load(Some(&p)).ok());
    let groups = if args.groups.is_empty() { GROUPS.to_vec() } else { args.groups.clone() };
    let how = args.how()?;
    let current: std::sync::Arc<std::sync::Mutex<(String, Instant)>> = std::sync::Arc::new(std::sync::Mutex::new((String::new(), Instant::now())));
    // the watchdog: a program past its time ends the worker (the adapter's compile cannot be cancelled)
    {
        let current = current.clone();
        let limit = Duration::from_secs(args.timeout);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let (h, t) = current.lock().unwrap().clone();
                if !h.is_empty() && t.elapsed() > limit {
                    println!("RESULT\t{h}\tblocked\ttimeout: over {} s (the adapter's compile or run)", limit.as_secs());
                    let _ = std::io::stdout().flush();
                    std::process::exit(3);
                }
            }
        });
    }
    for hash in read_list(&args.list)? {
        *current.lock().unwrap() = (hash.clone(), Instant::now());
        println!("START\t{hash}");
        std::io::stdout().flush()?;
        let r = match std::fs::read(container(&args.containers, &hash)) {
            Ok(bytes) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_one(&warp, validator.as_mut(), &hash, &bytes, &groups, args.seeds, how, probe_seconds(args.timeout))))
                .unwrap_or_else(|_| outcome(Verdict::Blocked, "panic in the harness")),
            Err(e) => outcome(Verdict::Blocked, format!("no container: {e}")),
        };
        *current.lock().unwrap() = (String::new(), Instant::now());
        println!("RESULT\t{hash}\t{}\t{}", r.verdict.word(), r.detail.replace(['\n', '\t'], " "));
        std::io::stdout().flush()?;
        // a removed device stays removed: a fresh worker takes the rest
        if lost_device(&r.detail) {
            std::process::exit(4);
        }
    }
    Ok(())
}

pub fn command(args: MeshArgs) -> Result<()> {
    args.how()?;
    if args.worker {
        return work(&args);
    }
    let list = read_list(&args.list)?;
    anyhow::ensure!(!list.is_empty(), "{} names no program", args.list.display());
    let started = Instant::now();
    let (mut results, caps) = sweep(&args, &list)?;
    // The programs that lost the device, once more as the groups next to the first.
    let lost: Vec<String> = list.iter().filter(|h| results.get(*h).is_some_and(|r| r.0 == "blocked" && lost_device(&r.1))).cloned().collect();
    if args.groups.is_empty() && !lost.is_empty() {
        let near = MeshArgs { groups: NEAR_GROUPS.to_vec(), ..args.clone() };
        results.extend(sweep(&near, &lost)?.0);
    }
    report(&args, &list, &results, &caps, started.elapsed())
}

fn lost_device(detail: &str) -> bool {
    detail.contains("0x887a0005") || detail.contains("device removed") || detail.contains("the worker died")
}

/// The programs of `list` through `args.jobs` workers: verdict and detail by hash, and what
/// the adapter said of its waves.
fn sweep(args: &MeshArgs, list: &[String]) -> Result<(BTreeMap<String, (String, String)>, String)> {
    let dir = super::run::work_dir();
    let jobs = args.jobs.max(1).min(list.len());
    let exe = std::env::current_exe()?;
    let mut handles = Vec::new();
    for j in 0..jobs {
        let slice: Vec<String> = list.iter().skip(j).step_by(jobs).cloned().collect();
        let (args, exe, dir) = (args.clone(), exe.clone(), dir.clone());
        handles.push(std::thread::spawn(move || supervise(&args, &exe, &dir, j, slice)));
    }
    let mut results: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut caps = String::new();
    for h in handles {
        let (found, c) = h.join().unwrap_or_default();
        results.extend(found.into_iter().map(|(hash, verdict, detail)| (hash, (verdict, detail))));
        if caps.is_empty() {
            caps = c;
        }
    }
    Ok((results, caps))
}

/// Runs workers over `todo` until every program has a result: a worker that dies or stays
/// silent past its time is ended, the program it was on is recorded, and another takes the
/// rest. Returns (hash, verdict, detail) and what the adapter said of its waves.
fn supervise(args: &MeshArgs, exe: &Path, dir: &Path, j: usize, mut todo: Vec<String>) -> (Vec<(String, String, String)>, String) {
    let mut out = Vec::new();
    let mut caps = String::new();
    let mut round = 0;
    while !todo.is_empty() {
        round += 1;
        let lf = dir.join(format!("mesh-{}-{j}-{round}.txt", std::process::id()));
        let _ = std::fs::write(&lf, todo.join("\n"));
        let mut cmd = Command::new(exe);
        cmd.arg("shader-diff").arg("mesh").arg(&args.containers).arg("--worker").arg("--list").arg(&lf);
        cmd.arg("--seeds").arg(args.seeds.to_string()).arg("--timeout").arg(args.timeout.to_string());
        if args.flip {
            cmd.arg("--flip");
        }
        if args.own {
            cmd.arg("--own");
        }
        cmd.arg("--classes").arg(&args.classes).arg("--first").arg(&args.first).arg("--reference").arg(&args.reference);
        if let Some(bits) = args.reference_bits {
            cmd.arg("--reference-bits").arg(bits.to_string());
        }
        if !args.groups.is_empty() {
            cmd.arg("--groups").arg(args.groups.iter().map(u32::to_string).collect::<Vec<_>>().join(","));
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                out.extend(todo.iter().map(|h| (h.clone(), "blocked".to_owned(), format!("worker did not start: {e}"))));
                break;
            }
        };
        let reader = std::io::BufReader::new(child.stdout.take().unwrap());
        let alive = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Instant::now()));
        {
            let (alive, seen, pid, limit) = (alive.clone(), seen.clone(), child.id(), Duration::from_secs(args.timeout + 20));
            std::thread::spawn(move || {
                while alive.load(std::sync::atomic::Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_secs(1));
                    if seen.lock().unwrap().elapsed() > limit {
                        let _ = Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).output();
                        break;
                    }
                }
            });
        }
        let mut last_started = String::new();
        let mut done: Vec<String> = Vec::new();
        for line in reader.lines().map_while(Result::ok) {
            *seen.lock().unwrap() = Instant::now();
            let f: Vec<&str> = line.splitn(4, '\t').collect();
            match f.first().copied() {
                Some("CAPS") if f.len() == 4 => caps = format!("{} (waves of {} to {} lanes)", f[3], f[1], f[2]),
                Some("START") => last_started = f.get(1).unwrap_or(&"").to_string(),
                Some("RESULT") if f.len() == 4 => {
                    done.push(f[1].to_owned());
                    out.push((f[1].to_owned(), f[2].to_owned(), f[3].to_owned()));
                }
                _ => {}
            }
        }
        alive.store(false, std::sync::atomic::Ordering::Relaxed);
        let status = child.wait();
        let _ = std::fs::remove_file(&lf);
        if !last_started.is_empty() && !done.contains(&last_started) {
            let status = status.map(|s| s.to_string()).unwrap_or_default();
            out.push((last_started.clone(), "blocked".into(), format!("timeout or crash: the worker died ({status})")));
            done.push(last_started);
        }
        let before = todo.len();
        todo.retain(|h| !done.contains(h));
        if todo.len() == before {
            out.extend(todo.iter().map(|h| (h.clone(), "blocked".to_owned(), "worker made no progress".to_owned())));
            break;
        }
    }
    (out, caps)
}

/// The counts a `same` (or `differ`) line carries, summed.
fn counts_of(detail: &str) -> Counts {
    let get = |key: &str| {
        detail
            .split(|c: char| c.is_whitespace() || c == '[' || c == ']')
            .find_map(|t| t.strip_prefix(key).and_then(|t| t.strip_prefix('=')))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    Counts { live: get("live"), distinct: get("distinct"), culled: get("culled"), none: get("none"), unplaced: get("unplaced"), values: get("values"), rounds: get("rounds"), nans: get("nans") }
}

fn report(args: &MeshArgs, list: &[String], results: &BTreeMap<String, (String, String)>, caps: &str, took: Duration) -> Result<()> {
    let mut lines = Vec::new();
    let mut tally: BTreeMap<String, usize> = BTreeMap::new();
    let mut why: BTreeMap<String, usize> = BTreeMap::new();
    let (mut total, mut idle, mut unstable, mut near) = (Counts::default(), 0, 0, 0);
    // (programs and counts by class, of those that are the same)
    let mut by_class: BTreeMap<String, (usize, Counts)> = BTreeMap::new();
    for hash in list {
        let Some((v, d)) = results.get(hash) else {
            *tally.entry("no result".into()).or_default() += 1;
            continue;
        };
        *tally.entry(v.clone()).or_default() += 1;
        match v.as_str() {
            "same" => {
                let n = counts_of(d);
                total.add(&n);
                idle += usize::from(n.live == 0);
                unstable += usize::from(d.contains("unstable="));
                near += usize::from(args.groups.is_empty() && d.split_whitespace().any(|t| t == "groups=0+1+2"));
                let class = d.split_whitespace().find_map(|t| t.strip_prefix("class=")).unwrap_or("?");
                let refer = d.split_whitespace().find_map(|t| t.strip_prefix("reference=")).unwrap_or("native");
                let e = by_class.entry(format!("class {class}, reference {refer}")).or_default();
                e.0 += 1;
                e.1.add(&n);
            }
            "blocked" | "refused" => {
                let reason: String = d.split(['(', ':']).next().unwrap_or(d).trim().chars().take(70).collect();
                *why.entry(format!("{v}: {reason}")).or_default() += 1;
            }
            _ => {}
        }
        let line = format!("{hash}  {v}  {d}");
        if !args.quiet || v == "differ" {
            println!("{line}");
        }
        lines.push(line);
    }
    let groups = if args.groups.is_empty() { format!("{GROUPS:?} (or {NEAR_GROUPS:?} where those lose the device)") } else { format!("{:?}", args.groups) };
    println!(
        "--- {} mesh programs in {:.0} s, {} seeds, groups {groups}, classes {}, first {}, reference {}{}{}; on {caps}",
        list.len(),
        took.as_secs_f64(),
        args.seeds,
        args.classes,
        args.first,
        args.reference,
        args.reference_bits.map_or(String::new(), |b| format!(" of {} lanes", 1u64 << b.min(32))),
        match (args.flip, args.own) {
            (true, _) => ", the vertex form run as the opposite corner",
            (_, true) => ", the mesh form's first-lane reads their own lane's",
            _ => "",
        }
    );
    for (k, n) in &tally {
        println!("{n:6}  {k}");
    }
    println!("in the programs that are the same: {total}");
    for (k, (programs, n)) in &by_class {
        println!("  {k}: {programs} programs, {n}");
    }
    println!("  of them {idle} with no live primitive in any world, {unstable} with a group left out as unstable, {near} run as the near groups");
    if !why.is_empty() {
        println!("not compared, by reason:");
        for (k, n) in &why {
            println!("{n:6}  {k}");
        }
    }
    if let Some(p) = &args.out {
        std::fs::write(p, lines.join("\n"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use larp_shader::emit::probe::ProbeOutput;

    use super::*;

    /// Layouts as the probes of a program with a position of four columns and a second
    /// output of two make them, for four lanes.
    fn layouts() -> (ProbeLayout, ProbeLayout) {
        let outputs = vec![ProbeOutput { name: "SV_Position".into(), index: 0, cols: 4 }, ProbeOutput { name: "TEXCOORD".into(), index: 0, cols: 2 }];
        let mesh = ProbeLayout { groups: 1, threads: 4, prims: 4, vertices: 4, slots: 16, prims_at: 64, vertices_at: 64 + 4 * 16, bytes: 4096, position: 0, outputs: outputs.clone(), ..ProbeLayout::default() };
        let vertex = ProbeLayout { groups: 1, threads: 12, prims: 0, vertices: 12, slots: 16, prims_at: 64, vertices_at: 64, bytes: 4096, position: 0, outputs, ..ProbeLayout::default() };
        (mesh, vertex)
    }

    fn put(log: &mut [u8], at: usize, v: u32) {
        log[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// What vertex `i` of the mesh form holds in slot `s`.
    fn value(i: u32, s: usize) -> u32 {
        (100.0 + i as f32 * 8.0 + s as f32).to_bits()
    }

    /// Logs of two forms that agree: vertex i wrote its position and both columns of the
    /// second output; primitive 0 is (0, 1, 2), primitive 1 is (3, 0, 0), primitive 2 is
    /// culled by its word and no lane exports primitive 3.
    fn logs() -> (Vec<u8>, Vec<u8>) {
        let (m, v) = layouts();
        let (mut lm, mut lv) = (vec![0u8; 4096], vec![0u8; 4096]);
        let written = [0usize, 1, 2, 3, 8, 9];
        for i in 0..4u32 {
            for &s in &written {
                let at = m.vertices_at as usize + (i as usize * 16 + s) * 8;
                put(&mut lm, at, value(i, s));
                put(&mut lm, at + 4, WRITTEN);
            }
        }
        let prims = [([0u32, 1, 2], PRIM_LIVE), ([3, 0, 0], PRIM_LIVE), ([0, 0, 0], PRIM_CULLED), ([0, 0, 0], PRIM_NONE)];
        for (p, (indices, state)) in prims.iter().enumerate() {
            let at = m.prims_at as usize + p * 16;
            for (k, &i) in indices.iter().enumerate() {
                put(&mut lm, at + 4 * k, i);
            }
            put(&mut lm, at + 12, *state);
            for c in 0..3 {
                let record = v.vertices_at as usize + (3 * p + c) * 16 * 8;
                if *state == PRIM_LIVE {
                    for &s in &written {
                        put(&mut lv, record + s * 8, value(indices[c], s));
                        put(&mut lv, record + s * 8 + 4, WRITTEN);
                    }
                } else {
                    for s in 0..4 {
                        put(&mut lv, record + s * 8, f32::NAN.to_bits());
                        put(&mut lv, record + s * 8 + 4, NAN_BLOCK);
                    }
                }
            }
        }
        (lm, lv)
    }

    #[test]
    fn logs_that_agree_are_the_same_and_counted() {
        let (m, v) = layouts();
        let (lm, lv) = logs();
        let n = compare(&m, &v, &lm, &lv).unwrap();
        assert_eq!(n, Counts { live: 2, distinct: 1, culled: 1, none: 1, unplaced: 0, values: 2 * 3 * 6, rounds: 0, nans: 0 });
        assert_eq!(counts_of(&format!("seed 1: x [{n}] unstable=1")), n);
    }

    /// Every kind of difference is found, at its primitive, corner and output.
    #[test]
    fn each_difference_is_found_where_it_is() {
        let (m, v) = layouts();
        let (lm, lv) = logs();
        let vertex_at = |p: usize, c: usize, s: usize| v.vertices_at as usize + ((3 * p + c) * 16 + s) * 8;
        let mesh_at = |i: usize, s: usize| m.vertices_at as usize + (i * 16 + s) * 8;
        let check = |lm: &[u8], lv: &[u8], primitive: u32, corner: Option<u32>, output: Option<(u32, u32)>, part: &str| {
            let d = compare(&m, &v, lm, lv).unwrap_err();
            assert_eq!((d.primitive, d.corner, d.output), (primitive, corner, output), "{}", d.what);
            assert!(d.what.contains(part), "{} lacks {part:?}", d.what);
        };
        // one bit of one value
        let mut b = lv.clone();
        put(&mut b, vertex_at(0, 1, 9), value(1, 9) ^ 1);
        check(&lm, &b, 0, Some(1), Some((1, 1)), "TEXCOORD0 column 1");
        // two corners swapped in the vertex form
        let mut b = lv.clone();
        let (x, y) = (vertex_at(0, 0, 0), vertex_at(0, 2, 0));
        for k in 0..16 * 8 {
            b.swap(x + k, y + k);
        }
        check(&lm, &b, 0, Some(0), Some((0, 0)), "SV_Position0 column 0");
        // an output only one form wrote, each way
        let mut b = lv.clone();
        put(&mut b, vertex_at(1, 2, 9) + 4, 0);
        check(&lm, &b, 1, Some(2), Some((1, 1)), "written by the mesh form");
        let mut b = lv.clone();
        put(&mut b, vertex_at(1, 0, 10) + 4, WRITTEN);
        check(&lm, &b, 1, Some(0), Some((1, 2)), "written by the vertex form");
        // the vertex form draws what the mesh form culls, or what no lane exports
        for (p, part) in [(2usize, "its word culls"), (3, "no lane exports")] {
            let mut b = lv.clone();
            put(&mut b, vertex_at(p, 1, 0) + 4, WRITTEN);
            check(&lm, &b, p as u32, Some(1), None, part);
        }
        // the vertex form culls what the mesh form draws
        let mut b = lv.clone();
        for s in 0..4 {
            put(&mut b, vertex_at(0, 2, s) + 4, NAN_BLOCK);
        }
        check(&lm, &b, 0, Some(2), None, "draws no corner");
        // ... which is right where the mesh form's vertex has no position
        let mut a = lm.clone();
        for s in 0..4 {
            put(&mut a, mesh_at(2, s) + 4, 0);
        }
        assert_eq!(compare(&m, &v, &a, &b).unwrap().unplaced, 1);
        // the mesh form's own log is checked too
        let mut a = lm.clone();
        put(&mut a, m.prims_at as usize + 2 * 16, 1);
        check(&a, &lv, 2, None, None, "not drawn and has indices");
        let mut a = lm.clone();
        put(&mut a, m.prims_at as usize + 16, 4);
        check(&a, &lv, 1, Some(0), None, "past its vertices");
        // and different outputs are no comparison at all
        let mut other = v.clone();
        other.position = 1;
        assert!(compare(&m, &other, &lm, &lv).is_err());
    }

    /// The program on the software adapter, if this machine has the corpus, the adapter and
    /// the disassembler: a class A program's two forms are the same over two worlds, and
    /// with the vertex form run as the opposite corner (the harness's own check) they are
    /// not. Passes with a note where one of the three is missing.
    #[test]
    fn a_program_of_the_corpus_is_the_same_and_its_flipped_corner_is_not() {
        // (a G-buffer program, `MS_VS_TransformD`, of shared reads; and one whose reads take
        // a lane's own value, which has a companion pass and the broadcast reference)
        for (hash, word) in [("00283a12a1b9d541", "class=A"), ("21bd00836e1dfae5", "reference=broadcast6 class=B")] {
            corpus_program(hash, word);
        }
    }

    /// The reads' first lanes, from the operands the lanes stored: for each read and wave
    /// the lowest lane that stored one, set at the wave's first lane, in each group's log.
    #[test]
    fn a_wave_reads_the_first_lane_that_ran() {
        let l = ProbeLayout { threads: 8, reads: 2, firsts_at: 64, bytes: 4096, ..ProbeLayout::default() };
        let mut log = vec![0u8; 2 * 4096];
        let mut stored = |group: usize, k: u32, t: u32, x: u32| {
            let at = group * 4096 + l.operand_at(k, t) as usize;
            log[at..at + 4].copy_from_slice(&x.to_le_bytes());
            log[at + 4..at + 8].copy_from_slice(&WRITTEN.to_le_bytes());
        };
        // read 0: lanes 2 and 3 of the first wave of four, lane 4 of the second; read 1:
        // lane 7 alone; the second group: lane 1 for read 1
        for (group, k, t, x) in [(0, 0, 3, 30), (0, 0, 2, 20), (0, 0, 4, 40), (0, 1, 7, 70), (1, 1, 1, 11)] {
            stored(group, k, t, x);
        }
        let at = |group: usize, k: u32, first: u32| group * 4096 + l.first_at(k, first) as usize;
        let want = |at: usize, x: u32| [(at, x), (at + 4, WRITTEN)];
        let waves_of_four = [want(at(0, 0, 0), 20), want(at(0, 0, 4), 40), want(at(0, 1, 4), 70), want(at(1, 1, 0), 11)].concat();
        assert_eq!(first_lanes(&l, &log, 2, 2), waves_of_four);
        // one wave of eight (and of more lanes than there are threads)
        let one_wave = [want(at(0, 0, 0), 20), want(at(0, 1, 0), 70), want(at(1, 1, 0), 11)].concat();
        assert_eq!(first_lanes(&l, &log, 2, 3), one_wave);
        assert_eq!(first_lanes(&l, &log, 2, 6), one_wave);
    }

    fn corpus_program(hash: &str, word: &str) {
        let dir = std::env::var_os("LARP_CORPUS_DIR").map(PathBuf::from).or_else(|| {
            std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join(r"Documents\victory-local\translator\containers"))
        });
        let Some(bytes) = dir.and_then(|d| std::fs::read(container(&d, hash)).ok()) else {
            eprintln!("shader-diff mesh test: no corpus on this machine, nothing run");
            return;
        };
        if dxtext::disassemble(&[]).is_err_and(|e| e.contains("did not start")) {
            eprintln!("shader-diff mesh test: no dxc on this machine, nothing run");
            return;
        }
        let warp = match Warp::new() {
            Ok(w) => w,
            Err(e) => {
                eprintln!("shader-diff mesh test: no software adapter ({e}), nothing run");
                return;
            }
        };
        apply_settings();
        let mut validator = Validator::default_path().and_then(|p| Validator::load(Some(&p)).ok());
        let same = run_one(&warp, validator.as_mut(), hash, &bytes, &NEAR_GROUPS, 2, How::default(), 60);
        assert_eq!(same.verdict, Verdict::Same, "{}", same.detail);
        let n = counts_of(&same.detail);
        assert!(n.distinct > 0 && n.values > 0, "nothing live to compare: {}", same.detail);
        assert!(same.detail.contains(word), "{word}: {}", same.detail);
        let flipped = run_one(&warp, validator.as_mut(), hash, &bytes, &NEAR_GROUPS, 2, How { flip: true, ..How::default() }, 60);
        assert_eq!(flipped.verdict, Verdict::Differ, "{}", flipped.detail);
    }
}
