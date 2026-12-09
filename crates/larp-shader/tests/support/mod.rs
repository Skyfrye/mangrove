//! Shared by the integration tests (`robustness`, `corpus`, `determinism`, `mutation`): a
//! guarded call (a thread of its own with a stack size and a timeout, its panic caught with
//! where it happened), a small PRNG, builders of synthetic containers from the formats
//! (`dxbc.rs`, `dxil.rs`, `native.rs`), and the local corpus: where it is, a fixed sample of
//! it, the golden records and the shader cache's encoding of a translation.
//!
//! The corpus (the title's containers) and everything made of it stay outside the
//! repository: the tests read them from local folders and print hashes, never bytes.

#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Condvar, Mutex, Once};
use std::time::Duration;

use larp_shader::emit::HostShader;
use larp_shader::{Container, FourCC, HwStage, RootType, ShaderError};

// ---------------------------------------------------------------------------------------------
// The guarded call

/// The default thread stack: what the layer's and the corpus tool's workers run with.
pub const STACK: usize = 2 << 20;

/// A panic caught: its message, where it was raised, and the first frame of this crate on
/// the way there (None when the backtrace names none).
#[derive(Debug, Clone)]
pub struct Panic {
    pub message: String,
    pub at: String,
    pub frame: Option<String>,
}

impl std::fmt::Display for Panic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "panicked at {}", self.at)?;
        if let Some(frame) = &self.frame {
            write!(f, " (in {frame})")?;
        }
        write!(f, ": {}", self.message)
    }
}

/// How a guarded call ended.
#[derive(Debug)]
pub enum Outcome<T> {
    Done(T),
    Panicked(Panic),
    Hung,
}

impl<T> Outcome<T> {
    pub fn is_done(&self) -> bool {
        matches!(self, Outcome::Done(_))
    }

    /// One line for a failure: `panicked at <where>: <message>` or `hung`.
    pub fn failure(&self) -> Option<String> {
        match self {
            Outcome::Done(_) => None,
            Outcome::Panicked(p) => Some(p.to_string()),
            Outcome::Hung => Some("hung (no result before the timeout)".into()),
        }
    }
}

thread_local! {
    /// The last panic on this thread: message, location, backtrace.
    static PANIC: RefCell<Option<(String, String, std::backtrace::Backtrace)>> = const { RefCell::new(None) };
    /// Within [`catching`]: panics are recorded, not printed.
    static QUIET: Cell<bool> = const { Cell::new(false) };
}

/// The panic hook that records the panics [`catching`] catches (and leaves every other
/// panic to the hook there was).
pub fn install_panic_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !QUIET.with(Cell::get) {
                previous(info);
                return;
            }
            let payload = info.payload();
            let message = payload
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "?".into());
            let at = info.location().map_or("?".into(), |l| format!("{}:{}", l.file(), l.line()));
            let trace = std::backtrace::Backtrace::force_capture();
            PANIC.with(|p| *p.borrow_mut() = Some((message, at, trace)));
        }));
    });
}

/// The first frame of `larp_shader` in a backtrace: `function at file:line`.
fn first_frame(trace: &std::backtrace::Backtrace) -> Option<String> {
    let text = trace.to_string();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let function = line.trim_start().split_once(": ").map(|(_, f)| f.trim());
        if let Some(function) = function.filter(|f| f.starts_with("larp_shader::")) {
            let at = lines.next().map(str::trim).and_then(|l| l.strip_prefix("at ")).unwrap_or("?");
            return Some(format!("{function} at {at}"));
        }
    }
    None
}

/// `f`, its panic caught (quietly) with where it was raised.
pub fn catching<T>(f: impl FnOnce() -> T) -> Result<T, Panic> {
    install_panic_hook();
    let was = QUIET.with(|q| q.replace(true));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    QUIET.with(|q| q.set(was));
    result.map_err(|_| match PANIC.with(|p| p.borrow_mut().take()) {
        Some((message, at, trace)) => Panic { message, at, frame: first_frame(&trace) },
        None => Panic { message: "?".into(), at: "?".into(), frame: None },
    })
}

/// At most this many guarded calls run at once in a test binary (the tests of a binary run
/// on parallel threads; translation threads are capped at 3 on this machine).
const PERMITS: usize = 3;
static RUNNING: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

struct Permit;

impl Permit {
    fn take() -> Permit {
        let (count, freed) = &RUNNING;
        let mut n = count.lock().unwrap_or_else(|e| e.into_inner());
        while *n >= PERMITS {
            n = freed.wait(n).unwrap_or_else(|e| e.into_inner());
        }
        *n += 1;
        Permit
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let (count, freed) = &RUNNING;
        *count.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        freed.notify_one();
    }
}

/// `f` on a thread of its own with a `stack`-byte stack: its value, or the panic it raised
/// (with where), or [`Outcome::Hung`] if it gave nothing within `timeout` (the thread is then
/// left running; the test that sees it fails). A stack overflow or an abort ends the whole
/// test process: no thread can catch those.
pub fn guarded<T: Send + 'static>(
    stack: usize,
    timeout: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Outcome<T> {
    let _permit = Permit::take();
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("guarded".into())
        .stack_size(stack)
        .spawn(move || {
            let _ = tx.send(catching(f));
        })
        .expect("spawn a guarded thread");
    match rx.recv_timeout(timeout) {
        Ok(Ok(v)) => Outcome::Done(v),
        Ok(Err(p)) => Outcome::Panicked(p),
        Err(RecvTimeoutError::Timeout) => Outcome::Hung,
        Err(RecvTimeoutError::Disconnected) => {
            Outcome::Panicked(Panic { message: "the thread ended without a result".into(), at: "?".into(), frame: None })
        }
    }
}

// ---------------------------------------------------------------------------------------------
// A small PRNG (SplitMix64): fixed seeds give fixed inputs on every machine.

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    /// Uniform in `0..n` (`n > 0`).
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next_u64() as u8).collect()
    }
}

// ---------------------------------------------------------------------------------------------
// Synthetic containers, built from the formats the crate documents.

/// A DXBC container of `parts` (`dxbc.rs`): header, part offsets, then each part as fourcc,
/// size, data. The digest is left zero (nothing on the way to a translation checks it).
pub fn dxbc(parts: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let table = 0x20 + 4 * parts.len();
    let total = table + parts.iter().map(|(_, d)| 8 + d.len()).sum::<usize>();
    let mut out = Vec::with_capacity(total);
    out.extend(b"DXBC");
    out.extend([0; 16]);
    out.extend(1u16.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend((total as u32).to_le_bytes());
    out.extend((parts.len() as u32).to_le_bytes());
    let mut offset = table;
    for (_, d) in parts {
        out.extend((offset as u32).to_le_bytes());
        offset += 8 + d.len();
    }
    for (fourcc, d) in parts {
        out.extend(*fourcc);
        out.extend((d.len() as u32).to_le_bytes());
        out.extend(*d);
    }
    out
}

pub fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + u32::from(x)) % 65521;
        b = (b + a) % 65521;
    }
    b << 16 | a
}

/// A zlib stream of `data` in stored (uncompressed) deflate blocks.
pub fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    if data.is_empty() {
        out.extend([1, 0, 0, 0xFF, 0xFF]);
    }
    let mut chunks = data.chunks(0xFFFF).peekable();
    while let Some(chunk) = chunks.next() {
        out.push(u8::from(chunks.peek().is_none()));
        out.extend((chunk.len() as u16).to_le_bytes());
        out.extend((!(chunk.len() as u16)).to_le_bytes());
        out.extend(chunk);
    }
    out.extend(adler32(data).to_be_bytes());
    out
}

/// The `XBCH` blob around a packed `FSSM` image (`native.rs`): magic, version 3, packed and
/// unpacked sizes, the zlib stream.
pub fn xbch(fssm: &[u8]) -> Vec<u8> {
    let stream = zlib_stored(fssm);
    let mut out = b"XBCH".to_vec();
    out.extend(3u32.to_le_bytes());
    out.extend((stream.len() as u64).to_le_bytes());
    out.extend((fssm.len() as u64).to_le_bytes());
    out.extend(stream);
    out
}

/// Where each stage's record offset sits in the `FSSM` payload (`native.rs` `SLOTS`).
pub fn slot_of(stage: HwStage) -> usize {
    match stage {
        HwStage::Ls => 0x08,
        HwStage::Hs => 0x10,
        HwStage::Es => 0x18,
        HwStage::Gs => 0x20,
        HwStage::Vs => 0x28,
        HwStage::Ps => 0x30,
        HwStage::Ms => 0x48,
        HwStage::Cs => 0x60,
    }
}

pub const ABSENT: u64 = 0xDEAD_BEEF_DEAD_BEEF;
pub const RECORD_SIZE: usize = 0x54;
/// The payload's header: the slot count and 12 record offsets.
pub const PAYLOAD_HEADER: usize = 0x68;

/// One native program as `native.rs` reads it: its record fields, the stage data after the
/// record, its root tables and its code.
#[derive(Clone, Debug)]
pub struct Native {
    pub stage: HwStage,
    pub wave32: bool,
    pub vgprs: u32,
    pub lds_bytes: u32,
    /// Root layout entries (20 bytes each).
    pub layout: Vec<[u8; 20]>,
    /// Used-resource entries (20 bytes each).
    pub used: Vec<[u8; 20]>,
    /// The bytes after the record (offsets in `native.rs` from E = record + 0x54).
    pub stage_data: Vec<u8>,
    pub code: Vec<u32>,
}

/// GFX10 words used below.
pub const S_ENDPGM: u32 = 0xBF81_0000;
pub const S_NOP: u32 = 0xBF80_0000;
/// `s_branch` by `delta` dwords from the next instruction.
pub fn s_branch(delta: i16) -> u32 {
    0xBF82_0000 | u32::from(delta as u16)
}
/// `s_cbranch_scc0` by `delta` dwords.
pub fn s_cbranch_scc0(delta: i16) -> u32 {
    0xBF84_0000 | u32::from(delta as u16)
}
/// `s_mov_b32 s<dst>, <src>` (SOP1 op 3; src 0x80 + n is the inline integer n, 0xFF a literal).
pub fn s_mov_b32(dst: u32, src: u32) -> u32 {
    0xBE80_0000 | dst << 16 | 0x03 << 8 | src
}
/// `v_mov_b32 v<dst>, <src>` (VOP1 op 1; src 256 + n is v<n>).
pub fn v_mov_b32(dst: u32, src: u32) -> u32 {
    0x7E00_0000 | dst << 17 | 0x01 << 9 | src
}
/// `s_cmp_eq_u32 <a>, <b>` (SOPC op 6).
pub fn s_cmp_eq_u32(a: u32, b: u32) -> u32 {
    0xBF00_0000 | 0x06 << 16 | b << 8 | a
}
/// `exp mrt0 v0, v1, v2, v3 done vm` (EXP: en 0xF, target 0, done, valid mask).
pub const EXP_MRT0_DONE: [u32; 2] = [0xF800_180F, 0x0302_0100];
/// `exp pos0 v0, v1, v2, v3 done` (target 12).
pub const EXP_POS0_DONE: [u32; 2] = [0xF800_08CF, 0x0302_0100];

impl Native {
    /// A program of `stage` with neutral stage data (no inputs or outputs, no export
    /// patches; compute: 64x1x1 threads) and `code`.
    pub fn new(stage: HwStage, code: &[u32]) -> Native {
        let mut stage_data = vec![0u8; stage_data_len(stage)];
        let put = |d: &mut Vec<u8>, at: usize, v: u32| d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        match stage {
            HwStage::Cs => {
                put(&mut stage_data, 0x28, 64);
                put(&mut stage_data, 0x2c, 1);
                put(&mut stage_data, 0x30, 1);
            }
            HwStage::Ps => {
                // the first two system VGPR pairs (perspective sample and center)
                put(&mut stage_data, 0x134, 0x3);
                for mrt in 0..8 {
                    put(&mut stage_data, 0x14c + mrt * (4 + 400), u32::MAX);
                }
            }
            HwStage::Ms => {
                stage_data[0x448..0x450].copy_from_slice(&[32, 0, 3, 0, 1, 0, 0, 2]);
            }
            _ => {}
        }
        Native {
            stage,
            wave32: true,
            vgprs: 8,
            lds_bytes: 0,
            layout: Vec::new(),
            used: Vec::new(),
            stage_data,
            code: code.to_vec(),
        }
    }
}

/// The stage data `native.rs` reads for `stage`, in bytes.
pub fn stage_data_len(stage: HwStage) -> usize {
    match stage {
        HwStage::Cs => 0x34,
        HwStage::Ps => 0x14c + 8 * (4 + 400),
        HwStage::Vs => 0x18c,
        HwStage::Ms => 0x450,
        _ => 0,
    }
}

/// An unpacked `FSSM` image holding `programs` (one per stage at most), and for each program
/// where its record and its code start in the image.
pub fn fssm(programs: &[Native]) -> (Vec<u8>, Vec<(usize, usize)>) {
    let mut payload = vec![0u8; PAYLOAD_HEADER];
    payload[0..8].copy_from_slice(&6u64.to_le_bytes());
    for at in (0x08..PAYLOAD_HEADER).step_by(8) {
        payload[at..at + 8].copy_from_slice(&ABSENT.to_le_bytes());
    }
    let mut places = Vec::new();
    for p in programs {
        let record = payload.len();
        payload[slot_of(p.stage)..slot_of(p.stage) + 8].copy_from_slice(&(record as u64).to_le_bytes());
        payload.resize(record + RECORD_SIZE, 0);
        payload.extend(&p.stage_data);
        let layout = payload.len();
        for e in &p.layout {
            payload.extend(e);
        }
        let used = payload.len();
        for e in &p.used {
            payload.extend(e);
        }
        payload.resize(payload.len().next_multiple_of(256), 0);
        let code = payload.len();
        for w in &p.code {
            payload.extend(w.to_le_bytes());
        }
        let r = &mut payload[record..record + RECORD_SIZE];
        r[0x00..0x08].copy_from_slice(&(code as u64).to_le_bytes());
        r[0x08..0x10].copy_from_slice(&(4 * p.code.len() as u64).to_le_bytes());
        r[0x14..0x18].copy_from_slice(&(if p.wave32 { 1u32 << 5 } else { 0 }).to_le_bytes());
        r[0x28..0x30].copy_from_slice(&(layout as u64).to_le_bytes());
        r[0x30..0x38].copy_from_slice(&(used as u64).to_le_bytes());
        r[0x38..0x3c].copy_from_slice(&(p.layout.len() as u32).to_le_bytes());
        r[0x3c..0x40].copy_from_slice(&(p.used.len() as u32).to_le_bytes());
        r[0x4c..0x50].copy_from_slice(&p.lds_bytes.to_le_bytes());
        r[0x50..0x54].copy_from_slice(&p.vgprs.to_le_bytes());
        places.push((record + 0x10, code + 0x10));
    }
    let mut image = b"FSSM".to_vec();
    image.extend(0x101u32.to_le_bytes());
    image.extend((payload.len() as u64).to_le_bytes());
    image.extend(payload);
    (image, places)
}

/// The DXIL program kind (`dxil.rs`) of a stage's program.
pub fn kind_of(stage: HwStage) -> u32 {
    match stage {
        HwStage::Ps => 0,
        HwStage::Vs => 1,
        HwStage::Cs => 5,
        HwStage::Ms => 13,
        HwStage::Gs => 2,
        HwStage::Hs => 3,
        HwStage::Ls | HwStage::Es => 4,
    }
}

/// A `DXIL` part (`dxil.rs`, `native.rs`): the program header, an `XDAT` index of
/// `blobs` (kind, bytes), a stub bitcode, then the blobs.
pub fn dxil_part(kind: u32, blobs: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let index = 0x24 + 12 * blobs.len();
    let bitcode_at = index.next_multiple_of(4);
    let bitcode: [u8; 8] = [0x42, 0x43, 0xC0, 0xDE, 0, 0, 0, 0];
    let mut part = vec![0u8; bitcode_at];
    part.extend(bitcode);
    let mut entries = Vec::new();
    for (k, blob) in blobs {
        part.resize(part.len().next_multiple_of(4), 0);
        entries.push((*k, part.len() as u32, blob.len() as u32));
        part.extend(blob);
    }
    part.resize(part.len().next_multiple_of(4), 0);
    let put = |p: &mut Vec<u8>, at: usize, v: u32| p[at..at + 4].copy_from_slice(&v.to_le_bytes());
    put(&mut part, 0x00, kind << 16 | 6 << 4 | 5);
    let dwords = (part.len() / 4) as u32;
    put(&mut part, 0x04, dwords);
    part[0x08..0x0C].copy_from_slice(b"DXIL");
    put(&mut part, 0x0C, 0x105);
    put(&mut part, 0x10, (bitcode_at - 8) as u32);
    put(&mut part, 0x14, bitcode.len() as u32);
    part[0x18..0x1C].copy_from_slice(b"XDAT");
    put(&mut part, 0x1C, blobs.len() as u32);
    put(&mut part, 0x20, 0x24);
    for (i, (k, offset, size)) in entries.into_iter().enumerate() {
        let at = 0x24 + 12 * i;
        put(&mut part, at, k);
        put(&mut part, at + 4, offset);
        put(&mut part, at + 8, size);
    }
    part
}

/// A whole container of `programs` (the first one's kind in the program header), with the
/// signature parts given (empty: left out).
pub fn container_of(programs: &[Native], isg1: &[u8], osg1: &[u8]) -> Vec<u8> {
    let (image, _) = fssm(programs);
    let part = dxil_part(programs.first().map_or(5, |p| kind_of(p.stage)), &[(0x0d, xbch(&image))]);
    let mut parts: Vec<(&[u8; 4], &[u8])> = Vec::new();
    if !isg1.is_empty() {
        parts.push((b"ISG1", isg1));
    }
    if !osg1.is_empty() {
        parts.push((b"OSG1", osg1));
    }
    parts.push((b"DXIL", &part));
    dxbc(&parts)
}

/// One signature element (`emit::signature`): name, semantic index, system value, component
/// type (1 uint, 2 sint, 3 float), register, mask.
pub struct Sig<'a> {
    pub name: &'a str,
    pub index: u32,
    pub system_value: u32,
    pub component: u32,
    pub register: u32,
    pub mask: u8,
}

/// An `ISG1`/`OSG1` part: count, 8, then 32-byte rows, then the names.
pub fn signature(elements: &[Sig]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend((elements.len() as u32).to_le_bytes());
    out.extend(8u32.to_le_bytes());
    let mut name_at = 8 + 32 * elements.len() as u32;
    let mut names = Vec::new();
    for e in elements {
        for v in [0, name_at, e.index, e.system_value, e.component, e.register] {
            out.extend(v.to_le_bytes());
        }
        out.extend([e.mask, e.mask, 0, 0]);
        out.extend(0u32.to_le_bytes());
        names.extend(e.name.as_bytes());
        names.push(0);
        name_at += e.name.len() as u32 + 1;
    }
    out.extend(names);
    out.resize(out.len().next_multiple_of(4), 0);
    out
}

/// A minimal program of each stage `translate` takes, with the signature parts it needs:
/// a compute program that ends at once (waves of 32 and of 64), a pixel program that writes
/// target 0, a vertex program that writes the position, a mesh program that ends at once.
pub fn minimal_programs() -> Vec<(&'static str, Vec<Native>, Vec<u8>, Vec<u8>)> {
    let cs32 = Native::new(HwStage::Cs, &[S_ENDPGM]);
    let mut cs64 = cs32.clone();
    cs64.wave32 = false;
    let ps = Native::new(
        HwStage::Ps,
        &[v_mov_b32(0, 0x80), v_mov_b32(1, 0x80), v_mov_b32(2, 0x80), v_mov_b32(3, 0xF2), EXP_MRT0_DONE[0], EXP_MRT0_DONE[1], S_ENDPGM],
    );
    let ps_out = signature(&[Sig { name: "SV_Target", index: 0, system_value: 64, component: 3, register: 0, mask: 0xF }]);
    let ps_in = signature(&[Sig { name: "SV_Position", index: 0, system_value: 1, component: 3, register: 0, mask: 0xF }]);
    let vs = Native::new(
        HwStage::Vs,
        &[v_mov_b32(0, 0x80), v_mov_b32(1, 0x80), v_mov_b32(2, 0x80), v_mov_b32(3, 0xF2), EXP_POS0_DONE[0], EXP_POS0_DONE[1], S_ENDPGM],
    );
    let vs_out = ps_in.clone();
    let ms = Native::new(HwStage::Ms, &[S_ENDPGM]);
    vec![
        ("cs32", vec![cs32], Vec::new(), Vec::new()),
        ("cs64", vec![cs64], Vec::new(), Vec::new()),
        ("ps", vec![ps], ps_in, ps_out),
        ("vs", vec![vs], Vec::new(), vs_out),
        ("ms", vec![ms], Vec::new(), Vec::new()),
    ]
}

/// [`minimal_programs`] as containers.
pub fn minimal_containers() -> Vec<(&'static str, Vec<u8>)> {
    minimal_programs().into_iter().map(|(name, programs, isg1, osg1)| (name, container_of(&programs, &isg1, &osg1))).collect()
}

// ---------------------------------------------------------------------------------------------
// The local corpus

pub const CORPUS_DIR: &str = r"C:\corpus\translator\containers";
pub const GOLDEN_DIR: &str = r"C:\corpus\translator\golden\nv";

/// The corpus folder (`LARP_CORPUS_DIR`, else the machine's), if it is there.
pub fn corpus_dir() -> Option<PathBuf> {
    let dir = std::env::var_os("LARP_CORPUS_DIR").map_or_else(|| PathBuf::from(CORPUS_DIR), PathBuf::from);
    dir.is_dir().then_some(dir)
}

/// The golden run's folder (`LARP_GOLDEN_DIR`, else the machine's `--host nv` run).
pub fn golden_dir() -> PathBuf {
    std::env::var_os("LARP_GOLDEN_DIR").map_or_else(|| PathBuf::from(GOLDEN_DIR), PathBuf::from)
}

/// The settings `larp corpus run --host nv` makes before it translates (as the layer does on
/// this machine's NVIDIA card): waves of at most 32 lanes, a view heap whose null slot is
/// 999,999, the title's views ending at 606,782, graphics stages adding `USER_ZERO` to their
/// user-data rows.
pub fn host_nv() {
    larp_shader::emit::set_host_max_wave(32);
    larp_shader::emit::set_host_nvidia(true);
    larp_shader::emit::set_view_heap_limit(999_999);
    larp_shader::emit::set_view_title_limit(606_782);
}

/// The translation switches (`LARP_SHADER_OPT` and the like) set in this process's
/// environment: the golden run was made with none.
pub fn switches_set() -> Vec<&'static str> {
    larp_shader::SWITCHES.iter().copied().filter(|s| std::env::var_os(s).is_some()).collect()
}

/// `LARP_CORPUS_ONLY`: hashes (or prefixes), comma separated.
pub fn only() -> Vec<String> {
    std::env::var("LARP_CORPUS_ONLY")
        .map(|v| v.split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default()
}

/// Every container of the corpus: hash, path, size.
pub fn corpus_files(dir: &Path) -> Vec<(String, PathBuf, u64)> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = e.path();
        if path.extension().is_none_or(|x| x != "cdxil") {
            continue;
        }
        let Some(hash) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else { continue };
        let size = e.metadata().map_or(0, |m| m.len());
        out.push((hash, path, size));
    }
    out.sort();
    out
}

/// The stage [`larp_shader::emit::translate`] translates in `container` (its vertex, pixel,
/// compute or mesh program's), as the corpus tool finds it.
pub fn stage_of(container: &[u8]) -> Option<HwStage> {
    let c = Container::parse(container).ok()?;
    let dxil = c.part(FourCC::DXIL)?;
    larp_shader::native_programs(dxil.data)
        .ok()?
        .into_iter()
        .map(|p| p.stage)
        .find(|s| matches!(s, HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms))
}

/// A fixed sample of small, fast containers: in hash order, of at most `max_size` bytes and,
/// where the golden run recorded them, of at most `max_ms` milliseconds there (normal and quad
/// mask variant together; run-to-run times vary several-fold for the slowest programs, not for
/// these), up to `quota` of each stage translated (pixel, compute, vertex, mesh, and None:
/// containers that do not get as far as a program); then the containers `LARP_CORPUS_ONLY`
/// names. The containers are named by their BLAKE3 hashes, so hash order is a fixed shuffle
/// of the corpus.
pub fn sample(dir: &Path, max_size: u64, max_ms: f64, quota: &[(Option<HwStage>, usize)]) -> Vec<(String, Vec<u8>)> {
    let files = corpus_files(dir);
    let golden = golden_dir();
    let mut left: Vec<(Option<HwStage>, usize)> = quota.to_vec();
    let mut out = Vec::new();
    for (hash, path, size) in &files {
        if left.iter().all(|(_, n)| *n == 0) {
            break;
        }
        if *size > max_size {
            continue;
        }
        if GoldenRecord::read(&golden, hash).is_some_and(|g| g.normal.ms + g.quad.ms > max_ms) {
            continue;
        }
        let Ok(bytes) = std::fs::read(path) else { continue };
        let stage = stage_of(&bytes);
        if let Some((_, n)) = left.iter_mut().find(|(s, n)| *s == stage && *n > 0) {
            *n -= 1;
            out.push((hash.clone(), bytes));
        }
    }
    let only = only();
    for (hash, path, _) in &files {
        if only.iter().any(|o| hash.starts_with(o.as_str()))
            && !out.iter().any(|(h, _)| h == hash)
            && let Ok(bytes) = std::fs::read(path)
        {
            out.push((hash.clone(), bytes));
        }
    }
    out
}

/// One translation as the corpus tool records it: `ok` with the encoded result, or
/// `err:<message>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Translated {
    pub status: String,
    pub encoded: Option<Vec<u8>>,
}

impl Translated {
    pub fn of(result: Result<HostShader, ShaderError>) -> Translated {
        match result {
            Ok(s) => Translated { status: "ok".into(), encoded: Some(encode(&s)) },
            Err(e) => Translated { status: format!("err:{e}"), encoded: None },
        }
    }

    pub fn encoded_len(&self) -> usize {
        self.encoded.as_ref().map_or(0, Vec::len)
    }

    /// The first 32 hex digits of the encoded result's BLAKE3; empty if none.
    pub fn digest(&self) -> String {
        self.encoded.as_ref().map_or(String::new(), |b| blake3::hash(b).to_hex()[..32].to_owned())
    }

    /// For a message: `ok <len> <digest>` or the status.
    pub fn short(&self) -> String {
        if self.encoded.is_some() {
            format!("{} {} {}", self.status, self.encoded_len(), self.digest())
        } else {
            self.status.chars().take(160).collect()
        }
    }
}

/// One outcome of a golden record: status, ms, encoded length, digest.
#[derive(Clone, Debug)]
pub struct GoldenOutcome {
    pub status: String,
    pub ms: f64,
    pub len: usize,
    pub digest: String,
}

/// A golden record (`meta/<hash>.tsv`, as `larp corpus run` writes it): hash, stage, the
/// normal translation's outcome, the quad mask variant's, checks.
#[derive(Clone, Debug)]
pub struct GoldenRecord {
    pub hash: String,
    pub stage: String,
    pub normal: GoldenOutcome,
    pub quad: GoldenOutcome,
}

impl GoldenRecord {
    pub fn parse(line: &str) -> Option<GoldenRecord> {
        let f: Vec<&str> = line.trim_end_matches(['\r', '\n']).split('\t').collect();
        let o = |i: usize| -> Option<GoldenOutcome> {
            Some(GoldenOutcome {
                status: f.get(i)?.to_string(),
                ms: f.get(i + 1)?.parse().ok()?,
                len: f.get(i + 2)?.parse().ok()?,
                digest: f.get(i + 3)?.to_string(),
            })
        };
        Some(GoldenRecord { hash: f.first()?.to_string(), stage: f.get(1)?.to_string(), normal: o(2)?, quad: o(6)? })
    }

    pub fn read(golden: &Path, hash: &str) -> Option<GoldenRecord> {
        let text = std::fs::read_to_string(golden.join("meta").join(format!("{hash}.tsv"))).ok()?;
        GoldenRecord::parse(&text)
    }
}

/// Every golden record, by hash.
pub fn golden_records(golden: &Path) -> BTreeMap<String, GoldenRecord> {
    let mut out = BTreeMap::new();
    for e in std::fs::read_dir(golden.join("meta")).into_iter().flatten().flatten() {
        if e.path().extension().is_some_and(|x| x == "tsv")
            && let Ok(text) = std::fs::read_to_string(e.path())
            && let Some(r) = GoldenRecord::parse(&text)
        {
            out.insert(r.hash.clone(), r);
        }
    }
    out
}

/// Whether the golden run is complete (`larp corpus run` writes `runs.log` at its end).
pub fn golden_complete(golden: &Path) -> bool {
    golden.join("runs.log").exists()
}

/// The shader cache's entry of `s`, byte for byte: a copy of `apps/larp/src/corpus.rs`'s
/// `encode` (itself a copy of `larp-gpu`'s `shader_cache::encode`, private there), so the
/// digests compare with the golden run's.
pub fn encode(s: &HostShader) -> Vec<u8> {
    const MAGIC: &[u8; 4] = b"VSH1";
    const STAGES: [HwStage; 8] =
        [HwStage::Ls, HwStage::Hs, HwStage::Es, HwStage::Gs, HwStage::Vs, HwStage::Ps, HwStage::Ms, HwStage::Cs];
    fn root_code(r: RootType) -> u32 {
        match r {
            RootType::Constants => 0,
            RootType::Descriptor => 1,
            RootType::Table => 2,
            RootType::ImmediateSampler => 3,
            RootType::ResourceHeap => 4,
            RootType::SamplerHeap => 5,
            RootType::Other(x) => 6 + x,
        }
    }
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }
    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }
    out
}
