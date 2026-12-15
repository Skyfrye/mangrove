//! DXIL as text (`dxc -dumpbin`): the resources a translated program reads through the
//! descriptor heap, and which table entry each is.

use std::path::PathBuf;
use std::process::Command;

/// The compiler: `DXC`, else the newest Windows Kit's, else `dxc` on the path.
pub fn dxc() -> PathBuf {
    if let Some(named) = std::env::var_os("DXC").filter(|d| !d.is_empty()) {
        return named.into();
    }
    let kits = std::path::Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut found: Vec<PathBuf> = std::fs::read_dir(kits)
        .into_iter()
        .flatten()
        .flatten()
        .map(|v| v.path().join("x64").join("dxc.exe"))
        .filter(|e| e.is_file())
        .collect();
    found.sort();
    found.pop().unwrap_or_else(|| "dxc".into())
}

pub fn disassemble(dxil: &[u8]) -> Result<String, String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!("shader-diff-{}-{}.dxil", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&path, dxil).map_err(|e| e.to_string())?;
    let out = Command::new(dxc()).arg("-dumpbin").arg(&path).output();
    let _ = std::fs::remove_file(&path);
    let out = out.map_err(|e| format!("dxc did not start: {e}"))?;
    if !out.status.success() {
        return Err(format!("dxc -dumpbin: {}", String::from_utf8_lossy(&out.stderr)));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

// ---------------------------------------------------------------------------------------------
// What a program reads through the descriptor heap

use std::collections::{BTreeSet, HashMap};

/// The kind of a resource, as the `annotateHandle` properties say (DXIL's `ResourceKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Props {
    pub p0: u32,
    pub p1: u32,
}

impl Props {
    pub fn kind(self) -> u32 {
        self.p0 & 0xff
    }
    pub fn uav(self) -> bool {
        self.p0 & 0x1000 != 0
    }
    pub fn rov(self) -> bool {
        self.p0 & 0x2000 != 0
    }
    /// A comparison sampler, or a UAV with a counter.
    pub fn flag8000(self) -> bool {
        self.p0 & 0x8000 != 0
    }
    pub fn comp_type(self) -> u32 {
        self.p1 & 0xff
    }
    pub fn comps(self) -> u32 {
        (self.p1 >> 8) & 0xff
    }
}

/// One `createHandleFromHeap` (annotated): which heap index it takes and what it makes.
#[derive(Debug, Clone)]
pub struct Site {
    pub sampler: bool,
    pub props: Props,
    /// The index when it does not depend on memory: a slot of the title's own.
    pub fixed: Option<u32>,
    /// The dwords of the table lists (`SLOT_TABLES`) the index is made of.
    pub dwords: BTreeSet<u32>,
    /// It depends on a list read at a dword the analysis could not work out.
    pub dyn_list: bool,
    /// It depends on other memory or on thread ids.
    pub other: bool,
    /// The handle's SSA name, for reports.
    pub at: String,
}

#[derive(Debug, Default)]
pub struct Analysis {
    pub sites: Vec<Site>,
    /// `; WaveSize=N` of the listing (0: none).
    pub wave_size: u32,
    /// Names of the operations the program calls that the harness cannot give a world for.
    pub unsupported: BTreeSet<String>,
    /// All operation names (for the survey).
    pub ops: BTreeSet<String>,
    pub numthreads: Option<[u32; 3]>,
    /// Root buffers read or written by binding: (class, register, space).
    pub bindings: BTreeSet<(u8, u32, u32)>,
    /// A UAV (heap or bound) the program does atomics on with 64 bits.
    pub int64_atomics: bool,
}

#[derive(Clone, Default, Debug)]
struct Info {
    known: Option<u64>,
    dwords: BTreeSet<u32>,
    dyn_list: bool,
    other: bool,
}

impl Info {
    fn constant(v: u64) -> Info {
        Info { known: Some(v), ..Info::default() }
    }
    fn opaque() -> Info {
        Info { other: true, ..Info::default() }
    }
    fn merge(&mut self, o: &Info) {
        self.dwords.extend(o.dwords.iter().copied());
        self.dyn_list |= o.dyn_list;
        self.other |= o.other;
    }
}

#[derive(Clone, Debug)]
enum Obj {
    Binding { lower: u32, space: u32, class: u8, props: Option<Props> },
    Heap { index: Info, sampler: bool, props: Option<Props> },
    /// `cbufferLoadLegacy` of the user data at this row (None: row unknown).
    UserRow(Option<u32>),
    /// A load from the table lists at this dword (None: unknown).
    ListLoad(Option<u32>),
    /// A load from a buffer the world fills with zeros (the memory directory, the view shifts).
    Zero,
}

/// Splits `s` at top-level commas (not inside braces, parentheses or brackets).
fn split_args(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, 0usize);
    for (i, c) in s.char_indices() {
        match c {
            '(' | '{' | '[' | '<' => depth += 1,
            ')' | '}' | ']' | '>' => depth -= 1,
            ',' if depth == 0 => {
                out.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    let last = s[start..].trim();
    if !last.is_empty() {
        out.push(last);
    }
    out
}

/// The integers of `{ i32 5, i8 2, i32 -1 }` (each token after an `i<bits>`).
fn typed_ints(s: &str) -> Vec<i64> {
    let toks: Vec<&str> = s.split(|c: char| c.is_whitespace() || matches!(c, ',' | '{' | '}')).filter(|t| !t.is_empty()).collect();
    let mut out = Vec::new();
    for w in toks.windows(2) {
        if w[0].len() > 1 && w[0].starts_with('i') && w[0][1..].bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(v) = w[1].parse::<i64>() {
                out.push(v);
            }
        }
    }
    out
}

fn width_mask(ty: &str) -> u64 {
    match ty {
        "i1" => 1,
        "i8" => 0xff,
        "i16" => 0xffff,
        "i32" => 0xffff_ffff,
        _ => u64::MAX,
    }
}

/// Analyses a listing. `user_data` is what the world puts in the user-data dwords (index ->
/// value; a dword it does not hold is unknown), `list_base` the first dword of each table list.
pub fn analyze(listing: &str, user_data: &HashMap<u32, u32>) -> Analysis {
    let mut a = Analysis::default();
    for l in listing.lines() {
        if let Some(w) = l.strip_prefix("; WaveSize=") {
            a.wave_size = w.trim().parse().unwrap_or(0);
        }
    }
    // the entry's metadata: numthreads
    let meta: HashMap<&str, &str> = listing
        .lines()
        .filter_map(|l| l.strip_prefix('!').and_then(|r| r.split_once(" = ")).map(|(k, v)| (k, v)))
        .collect();
    for v in meta.values() {
        if let Some(rest) = v.split(", i32 4, !").nth(1) {
            let id: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if let Some(t) = meta.get(id.as_str()) {
                let nums = typed_ints(t);
                if nums.len() == 3 {
                    a.numthreads = Some([nums[0] as u32, nums[1] as u32, nums[2] as u32]);
                }
            }
        }
    }
    let Some(start) = listing.find("define void @main()") else {
        a.unsupported.insert("no entry point".into());
        return a;
    };
    let body: Vec<&str> = listing[start..].lines().skip(1).take_while(|l| *l != "}").collect();
    let mut vals: HashMap<String, Info> = HashMap::new();
    let mut objs: HashMap<String, Obj> = HashMap::new();
    // phis can name later values: a few passes until nothing changes
    for pass in 0..4 {
        let before = (vals.len(), vals.values().map(|v| v.dwords.len() + usize::from(v.other) + usize::from(v.dyn_list) + usize::from(v.known.is_some())).sum::<usize>());
        a.sites.clear();
        a.ops.clear();
        a.bindings.clear();
        for raw in &body {
            let line = raw.split(" ; ").next().unwrap_or(raw).trim();
            if line.is_empty() || line.starts_with(';') || line.ends_with(':') && !line.contains('=') {
                continue;
            }
            let (dst, rhs) = match line.split_once(" = ") {
                Some((d, r)) if d.starts_with('%') => (Some(d.to_owned()), r),
                _ => (None, line),
            };
            // operand -> Info
            let operand = |tok: &str, vals: &HashMap<String, Info>| -> Info {
                let tok = tok.trim();
                // "i32 %12", "i32 5", "float 1.0", "%name"
                let (ty, val) = tok.split_once(' ').unwrap_or(("", tok));
                if val.starts_with('%') {
                    return vals.get(val).cloned().unwrap_or_default();
                }
                if val == "undef" {
                    return Info::default();
                }
                if val == "true" {
                    return Info::constant(1);
                }
                if val == "false" {
                    return Info::constant(0);
                }
                if let Ok(n) = val.parse::<i64>() {
                    return Info::constant(n as u64 & width_mask(ty));
                }
                Info::default()
            };
            let mut ops_of = |rhs: &str| -> Vec<String> { split_args(rhs).into_iter().map(str::to_owned).collect() };
            let word = rhs.split_whitespace().next().unwrap_or("");
            match word {
                "call" => {
                    let Some(at) = rhs.find("@dx.op.") else { continue };
                    let after = &rhs[at + 7..];
                    let Some((name, args)) = after.split_once('(') else { continue };
                    let args = args.rsplit_once(')').map_or(args, |x| x.0);
                    let args = split_args(args);
                    a.ops.insert(name.to_owned());
                    let base = name.split('.').next().unwrap_or(name);
                    let arg_info = |i: usize, vals: &HashMap<String, Info>| args.get(i).map(|t| operand(t, vals)).unwrap_or_default();
                    let hname = |i: usize| -> Option<String> {
                        args.get(i).and_then(|t| t.split_whitespace().last()).map(str::to_owned)
                    };
                    let mut out = Info::opaque();
                    match base {
                        "createHandleFromBinding" => {
                            // %dx.types.ResBind { i32 L, i32 U, i32 space, i8 class }
                            let nums: Vec<i64> = args.get(1).map(|s| typed_ints(s)).unwrap_or_default();
                            if nums.len() >= 4 {
                                let (lower, space, class) = (nums[0] as u32, nums[2] as u32, nums[3] as u8);
                                a.bindings.insert((class, lower, space));
                                if let Some(d) = &dst {
                                    objs.insert(d.clone(), Obj::Binding { lower, space, class, props: None });
                                }
                            }
                            continue;
                        }
                        "createHandleFromHeap" => {
                            let index = arg_info(1, &vals);
                            let sampler = args.get(2).is_some_and(|s| s.ends_with("true"));
                            if let Some(d) = &dst {
                                objs.insert(d.clone(), Obj::Heap { index, sampler, props: None });
                            }
                            continue;
                        }
                        "annotateHandle" => {
                            let props = args.get(2).map(|s| {
                                let nums = typed_ints(s);
                                Props { p0: nums.first().copied().unwrap_or(0) as u32, p1: nums.get(1).copied().unwrap_or(0) as u32 }
                            });
                            let src = hname(1).and_then(|h| objs.get(&h).cloned());
                            if let (Some(d), Some(src)) = (&dst, src) {
                                let made = match src {
                                    Obj::Binding { lower, space, class, .. } => Obj::Binding { lower, space, class, props },
                                    Obj::Heap { index, sampler, .. } => {
                                        if let Some(p) = props {
                                            a.sites.push(Site {
                                                sampler,
                                                props: p,
                                                fixed: index.known.filter(|_| index.dwords.is_empty() && !index.dyn_list && !index.other).map(|k| k as u32),
                                                dwords: index.dwords.clone(),
                                                dyn_list: index.dyn_list,
                                                other: index.other,
                                                at: d.clone(),
                                            });
                                        }
                                        Obj::Heap { index, sampler, props }
                                    }
                                    other => other,
                                };
                                objs.insert(d.clone(), made);
                            }
                            continue;
                        }
                        "cbufferLoadLegacy" => {
                            let h = hname(1).and_then(|h| objs.get(&h).cloned());
                            let row = arg_info(2, &vals);
                            if let (Some(d), Some(Obj::Binding { lower: 0, space: 0, class: 2, .. })) = (&dst, h) {
                                objs.insert(d.clone(), Obj::UserRow(row.known.map(|r| r as u32)));
                            } else if let Some(d) = &dst {
                                objs.insert(d.clone(), Obj::UserRow(None));
                                // (a constant buffer of another binding: its bytes are random)
                                vals.insert(d.clone(), Info::opaque());
                            }
                            continue;
                        }
                        "rawBufferLoad" | "bufferLoad" => {
                            let h = hname(1).and_then(|h| objs.get(&h).cloned());
                            let off = arg_info(2, &vals);
                            let is_list = matches!(h, Some(Obj::Binding { lower: 252, space: 1, class: 0, .. }));
                            let zeros = matches!(h, Some(Obj::Binding { lower: 253 | 254, space: 1, class: 0, .. }));
                            if let (Some(d), true) = (&dst, zeros) {
                                objs.insert(d.clone(), Obj::Zero);
                                continue;
                            }
                            if let (Some(d), true) = (&dst, is_list) {
                                let dword = if base == "rawBufferLoad" { off.known.map(|o| (o / 4) as u32) } else { None };
                                objs.insert(d.clone(), Obj::ListLoad(dword));
                                continue;
                            }
                            out = Info::opaque();
                        }
                        "binary" => {
                            let op = arg_info(0, &vals).known.unwrap_or(0);
                            let (x, y) = (arg_info(1, &vals), arg_info(2, &vals));
                            let mut r = x.clone();
                            r.merge(&y);
                            r.known = match (x.known, y.known, op) {
                                (Some(p), Some(q), 40) => Some(p.min(q)),
                                (Some(p), Some(q), 39) => Some(p.max(q)),
                                (Some(p), Some(q), 38) => Some((p as u32 as i32).min(q as u32 as i32) as u32 as u64),
                                (Some(p), Some(q), 37) => Some((p as u32 as i32).max(q as u32 as i32) as u32 as u64),
                                _ => None,
                            };
                            out = r;
                        }
                        "unary" | "tertiary" | "quaternary" | "unaryBits" | "binaryWithTwoOuts" | "legacyF16ToF32" | "legacyF32ToF16" | "bfrev" | "countbits" | "isSpecialFloat" | "makeDouble" | "splitDouble" | "dot2" | "dot3" | "dot4" | "waveReadLaneFirst" | "waveReadLaneAt" | "waveActiveOp" | "waveActiveBit" | "waveActiveAllEqual" | "waveAllTrue" | "waveAnyTrue" | "wavePrefixOp" | "waveActiveBallot" => {
                            let mut r = Info::default();
                            for i in 1..args.len() {
                                r.merge(&arg_info(i, &vals));
                            }
                            // wave ops mix lanes: the result is not any one lane's value
                            if base.starts_with("wave") {
                                r.other = true;
                            }
                            out = r;
                        }
                        "groupId" | "threadId" | "threadIdInGroup" | "flattenedThreadIdInGroup" | "waveGetLaneIndex" | "waveGetLaneCount" => {
                            out = Info::opaque();
                        }
                        _ => {
                            out = Info::opaque();
                            if matches!(base, "rayQuery_TraceRayInline" | "allocateRayQuery" | "rayQuery_Proceed" | "allocateRayQuery2" | "traceRay" | "dispatchMesh" | "setMeshOutputCounts" | "emitIndices" | "storeVertexOutput" | "storePrimitiveOutput") {
                                a.unsupported.insert(base.to_owned());
                            }
                            if base == "atomicBinOp" || base == "atomicCompareExchange" {
                                if name.ends_with(".i64") {
                                    a.int64_atomics = true;
                                }
                            }
                        }
                    }
                    if let Some(d) = dst {
                        vals.insert(d, out);
                    }
                }
                "extractvalue" => {
                    // extractvalue %dx.types.X %n, c
                    let parts = ops_of(rhs.trim_start_matches("extractvalue").trim());
                    let src = parts.first().and_then(|p| p.split_whitespace().last()).map(str::to_owned).unwrap_or_default();
                    let c: u32 = parts.get(1).and_then(|c| c.trim().parse().ok()).unwrap_or(0);
                    let Some(d) = dst else { continue };
                    let info = match objs.get(&src) {
                        Some(Obj::UserRow(Some(row))) => match user_data.get(&(row * 4 + c)) {
                            Some(v) => Info::constant(u64::from(*v)),
                            None => Info::opaque(),
                        },
                        Some(Obj::UserRow(None)) => Info::opaque(),
                        Some(Obj::ListLoad(Some(dw))) => Info { dwords: BTreeSet::from([dw + c]), ..Info::default() },
                        Some(Obj::ListLoad(None)) => Info { dyn_list: true, ..Info::default() },
                        Some(Obj::Zero) => Info::constant(0),
                        _ => vals.get(&src).cloned().unwrap_or_else(Info::opaque),
                    };
                    vals.insert(d, info);
                }
                "phi" => {
                    // phi i32 [ a, %b ], [ c, %d ]
                    let Some(d) = dst else { continue };
                    let rest = rhs.trim_start_matches("phi").trim();
                    let (ty, list) = rest.split_once(' ').unwrap_or(("", rest));
                    let mut r = Info::default();
                    let mut known: Option<Option<u64>> = None;
                    for part in list.split("],") {
                        let inner = part.trim().trim_start_matches('[').trim_end_matches(']');
                        let v = inner.split(',').next().unwrap_or("").trim();
                        let i = operand(&format!("{ty} {v}"), &vals);
                        r.merge(&i);
                        known = Some(match known {
                            None => i.known,
                            Some(k) if k == i.known => k,
                            _ => None,
                        });
                    }
                    r.known = known.flatten();
                    // (a loop-carried phi that changes is not a constant)
                    if r.known.is_some() && pass == 0 {
                        // the incoming value from a later block may differ: unknown until the passes agree
                        r.known = None;
                    }
                    vals.insert(d, r);
                }
                "select" => {
                    let Some(d) = dst else { continue };
                    let parts = ops_of(rhs.trim_start_matches("select").trim());
                    let (c, x, y) = (operand(&parts[0], &vals), operand(parts.get(1).map_or("", |s| s), &vals), operand(parts.get(2).map_or("", |s| s), &vals));
                    let mut r = c.clone();
                    r.merge(&x);
                    r.merge(&y);
                    r.known = match c.known {
                        Some(0) => y.known,
                        Some(_) => x.known,
                        None => None,
                    };
                    vals.insert(d, r);
                }
                "icmp" | "fcmp" => {
                    let Some(d) = dst else { continue };
                    let toks: Vec<&str> = rhs.splitn(3, ' ').collect();
                    let pred = toks.get(1).copied().unwrap_or("");
                    let rest = toks.get(2).copied().unwrap_or("");
                    let (ty, ops) = rest.split_once(' ').unwrap_or(("", rest));
                    let ops: Vec<&str> = ops.split(',').map(str::trim).collect();
                    let x = operand(&format!("{ty} {}", ops.first().unwrap_or(&"")), &vals);
                    let y = operand(&format!("{ty} {}", ops.get(1).unwrap_or(&"")), &vals);
                    let mut r = x.clone();
                    r.merge(&y);
                    r.known = match (word, x.known, y.known) {
                        ("icmp", Some(p), Some(q)) => {
                            let (sp, sq) = (p as u32 as i32, q as u32 as i32);
                            match pred {
                                "eq" => Some(p == q),
                                "ne" => Some(p != q),
                                "ugt" => Some(p > q),
                                "uge" => Some(p >= q),
                                "ult" => Some(p < q),
                                "ule" => Some(p <= q),
                                "sgt" => Some(sp > sq),
                                "sge" => Some(sp >= sq),
                                "slt" => Some(sp < sq),
                                "sle" => Some(sp <= sq),
                                _ => None,
                            }.map(u64::from)
                        }
                        _ => None,
                    };
                    vals.insert(d, r);
                }
                "add" | "sub" | "mul" | "shl" | "lshr" | "ashr" | "and" | "or" | "xor" | "udiv" | "urem" | "sdiv" | "srem" => {
                    let Some(d) = dst else { continue };
                    let rest: Vec<&str> = rhs.split_whitespace().collect();
                    // skip flags (nuw nsw exact) to the type
                    let ti = rest.iter().position(|t| t.starts_with('i') && t[1..].chars().all(|c| c.is_ascii_digit()) && t.len() > 1).unwrap_or(1);
                    let ty = rest[ti];
                    let tail = rest[ti + 1..].join(" ");
                    let ops: Vec<&str> = tail.split(',').map(str::trim).collect();
                    let x = operand(&format!("{ty} {}", ops.first().unwrap_or(&"")), &vals);
                    let y = operand(&format!("{ty} {}", ops.get(1).unwrap_or(&"")), &vals);
                    let mut r = x.clone();
                    r.merge(&y);
                    let m = width_mask(ty);
                    r.known = match (x.known, y.known) {
                        (Some(p), Some(q)) => {
                            let bits = if ty == "i32" { 32 } else if ty == "i64" { 64 } else { 32 };
                            let v = match word {
                                "add" => p.wrapping_add(q),
                                "sub" => p.wrapping_sub(q),
                                "mul" => p.wrapping_mul(q),
                                "shl" => if q < bits { p << q } else { 0 },
                                "lshr" => if q < bits { p >> q } else { 0 },
                                "ashr" => if ty == "i32" { ((p as u32 as i32) >> q.min(31)) as u32 as u64 } else { 0 },
                                "and" => p & q,
                                "or" => p | q,
                                "xor" => p ^ q,
                                "udiv" => if q != 0 { p / q } else { 0 },
                                "urem" => if q != 0 { p % q } else { 0 },
                                _ => 0,
                            };
                            let ok = !matches!(word, "sdiv" | "srem");
                            ok.then_some(v & m)
                        }
                        _ => None,
                    };
                    vals.insert(d, r);
                }
                "zext" | "trunc" | "bitcast" | "sext" | "uitofp" | "sitofp" | "fptoui" | "fptosi" | "fpext" | "fptrunc" => {
                    let Some(d) = dst else { continue };
                    // zext i32 %x to i64
                    let body = rhs.trim_start_matches(word).trim();
                    let (src, to) = body.split_once(" to ").unwrap_or((body, ""));
                    let mut r = operand(src, &vals);
                    r.known = match (word, r.known) {
                        ("zext" | "bitcast", Some(v)) if to.starts_with('i') => Some(v & width_mask(to.trim())),
                        ("trunc", Some(v)) => Some(v & width_mask(to.trim())),
                        _ => None,
                    };
                    vals.insert(d, r);
                }
                "getelementptr" | "load" | "atomicrmw" | "cmpxchg" | "extractelement" | "insertvalue" | "insertelement" | "shufflevector" => {
                    if let Some(d) = dst {
                        vals.insert(d, Info::opaque());
                    }
                }
                _ => {}
            }
        }
        let after = (vals.len(), vals.values().map(|v| v.dwords.len() + usize::from(v.other) + usize::from(v.dyn_list) + usize::from(v.known.is_some())).sum::<usize>());
        if after == before && pass > 0 {
            break;
        }
    }
    a
}

/// The container with the compute wave-size requirement taken out of its `PSV0` (what the
/// runtime checks against the device; WARP has 4-lane waves only), and its digest set. The
/// program then runs in WARP's waves of 4: cross-lane code that assumes the console's lanes
/// computes something else than on the card, equally in both translations, so a result is
/// weak evidence for such a program (the report says so).
pub fn without_wave_size(dxil: &[u8]) -> Option<Vec<u8>> {
    let mut out = dxil.to_vec();
    let count = u32::from_le_bytes(out.get(28..32)?.try_into().ok()?) as usize;
    let mut patched = false;
    for i in 0..count {
        let off = u32::from_le_bytes(out.get(32 + 4 * i..36 + 4 * i)?.try_into().ok()?) as usize;
        if out.get(off..off + 4)? == b"PSV0" {
            let info = off + 8 + 4;
            out.get(info + 24..info + 28)?;
            out[info + 16..info + 20].copy_from_slice(&0u32.to_le_bytes());
            out[info + 20..info + 24].copy_from_slice(&u32::MAX.to_le_bytes());
            patched = true;
        }
    }
    if !patched {
        return None;
    }
    let digest = larp_shader::emit::container_digest(&out);
    out[4..20].copy_from_slice(&digest);
    Some(out)
}
