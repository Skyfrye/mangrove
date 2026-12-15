//! Story-mode cash through the game's own inventory code: the wallet, the bank and the stash.
//!
//! Ported to Rust from Kerosene's `src/wallet.cpp` (ACDevkit/Kerosene, MIT), which credits
//! KillianG/gta6-mod-sdk `src/game/wallet.cpp` (MIT) and letilav0/VISE
//! `plugins/vise-menu/src/scarlett_runtime.cpp` (MIT) for the walk of the player's inventory,
//! the item checks, the HUD "wallet updated" call and the RVAs and bucket hashes. They are for
//! one build only: PE timestamp 0x6AF783D4 (Xbox Series 1.0.2.1).
//!
//! What keeps it from hurting anything:
//! - nothing is called unless the image has this build's timestamp and size and the first
//!   twelve bytes of every game function used match what those projects recorded ([`verify`]);
//! - every call into the game goes through [`crate::guard`]; a fault turns the feature off for
//!   the session;
//! - the cash item is checked (its definition's type hash) before a byte is written, and the
//!   value is read back after;
//! - nothing runs unless a menu row is pressed: no hooks, no scanning, no timers.
//!
//! Limits: the wallet holds at most $20,000 and needs a cash item already (it may not exist at
//! $0); the bank is a separate bucket.

use std::ffi::c_void;
use std::sync::Mutex;

use windows_sys::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

pub const BUILD_STAMP: u32 = 0x6AF7_83D4;
pub const IMAGE_SIZE: u32 = 0x0B06_D000;
/// joaat("currency_cash"): the item's type.
const MONEY_ITEM: u32 = 0x7C40_7083;
/// Wallet, bank, stash.
const BUCKET_HASH: [u32; 3] = [0x96F2_DE61, 0x545A_A73A, 0xA176_8710];
/// Item: int64 quantity, pointer to its definition, whose +8 is the type hash.
const QTY_OFF: u64 = 0x18;
const DEF_OFF: u64 = 0x38;
const DEF_HASH_OFF: u64 = 0x08;
/// The local player's physical entity; +0x9C is its ped handle.
const INFO_RVA: u64 = 0x0AB5_6E38;
const PED_HANDLE_OFF: u64 = 0x9C;
const ENTITY_FROM_HANDLE_RVA: u64 = 0x050A_B0D0;
const BANK_RVA: u64 = 0x00B7_C910;
const STASH_RVA: u64 = 0x00B7_C990;
const CASH_RVA: u64 = 0x00B7_C9E0;
const TOTAL_RVA: u64 = 0x00B7_CA30;
const READY_RVA: u64 = 0x0012_9270;
const CURRENCY_DEF_RVA: u64 = 0x0333_8D40;
const FOR_EACH_RVA: u64 = 0x02EB_7360;
const ITEM_LOOKUP_RVA: u64 = 0x02EB_6CA0;
const COPY16_RVA: u64 = 0x008D_04C0;
const NOOP_RVA: u64 = 0x0000_4380;
const HUD_RVA: u64 = 0x00B7_CA60;

pub const WALLET_CAP: i64 = 20_000;
/// Clear of any 32-bit arithmetic on the HUD side.
pub const BANK_CAP: i64 = 2_000_000_000;

/// The first twelve bytes of each game function used.
pub const SIGS: [(u32, [u8; 12]); 12] = [
    (HUD_RVA as u32, [0x48, 0x83, 0xEC, 0x48, 0x48, 0x8D, 0x44, 0x24, 0x40, 0x4C, 0x8D, 0x5C]),
    (BANK_RVA as u32, [0x48, 0x83, 0xEC, 0x28, 0x48, 0x8B, 0x05, 0x1D, 0xA5, 0xFD, 0x09, 0x48]),
    (STASH_RVA as u32, [0x48, 0x83, 0xEC, 0x28, 0x48, 0x8B, 0x05, 0x9D, 0xA4, 0xFD, 0x09, 0x48]),
    (CASH_RVA as u32, [0x48, 0x83, 0xEC, 0x28, 0x48, 0x8B, 0x05, 0x4D, 0xA4, 0xFD, 0x09, 0x48]),
    (TOTAL_RVA as u32, [0x48, 0x83, 0xEC, 0x28, 0x48, 0x8B, 0x05, 0xFD, 0xA3, 0xFD, 0x09, 0x48]),
    (READY_RVA as u32, [0x48, 0x89, 0xD0, 0x48, 0x85, 0xD2, 0x74, 0x0A, 0x89, 0xCA, 0x48, 0x89]),
    (CURRENCY_DEF_RVA as u32, [0x56, 0x48, 0x8B, 0x05, 0x58, 0xE8, 0x87, 0x07, 0x48, 0x85, 0xC0, 0x74]),
    (FOR_EACH_RVA as u32, [0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0xF8, 0x00, 0x00, 0x00]),
    (ITEM_LOOKUP_RVA as u32, [0x56, 0x57, 0x66, 0x85, 0xD2, 0x74, 0x6D, 0x0F, 0xB7, 0xD2, 0xC1, 0xE2]),
    (COPY16_RVA as u32, [0x48, 0x85, 0xC9, 0x74, 0x08, 0xC5, 0xF8, 0x10, 0x02, 0xC5, 0xF8, 0x11]),
    (NOOP_RVA as u32, [0xC3, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC]),
    (ENTITY_FROM_HANDLE_RVA as u32, [0x48, 0x83, 0xEC, 0x28, 0xE8, 0x17, 0x00, 0x00, 0x00, 0x48, 0x85, 0xC0]),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bucket {
    Wallet = 0,
    Bank = 1,
    Stash = 2,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    Ok,
    Unsupported,
    NoPlayer,
    NotReady,
    NoCashItem,
    Invalid,
    AtLimit,
    Faulted,
    NotWritten,
}

impl Outcome {
    pub fn text(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Unsupported => "not available on this game build",
            Outcome::NoPlayer => "no player character right now",
            Outcome::NotReady => "the inventory isn't ready yet",
            Outcome::NoCashItem => "no cash item yet (it may be empty at $0): get some money any normal way first",
            Outcome::Invalid => "that amount can't be applied",
            Outcome::AtLimit => "already full (the wallet holds at most $20,000)",
            Outcome::Faulted => "the game code faulted; cash editing is off until you restart",
            Outcome::NotWritten => "the value did not stay (read back differs); cash editing is off until you restart",
        }
    }
}

// ---- the pure parts ---------------------------------------------------------------------------

/// Whether every check of the image passes. `read(rva, out)` fills `out` from the image at
/// `rva` (false if it can't be read). Gives the reason it is not this build, if so.
pub fn verify(read: &mut dyn FnMut(u64, &mut [u8]) -> bool) -> Result<(), String> {
    let mut b4 = [0u8; 4];
    if !read(0x3C, &mut b4) {
        return Err("the game image can't be read".into());
    }
    let pe = u32::from_le_bytes(b4) as u64;
    if !(0x40..=0x1000).contains(&pe) || !read(pe + 8, &mut b4) {
        return Err("the game image can't be read".into());
    }
    let stamp = u32::from_le_bytes(b4);
    if !read(pe + 0x18 + 0x38, &mut b4) {
        return Err("the game image can't be read".into());
    }
    let size = u32::from_le_bytes(b4);
    if stamp != BUILD_STAMP || size != IMAGE_SIZE {
        return Err(format!("needs game build 1.0.2.1 (this one is {stamp:08X})"));
    }
    for (rva, want) in SIGS {
        let mut now = [0u8; 12];
        if !read(u64::from(rva), &mut now) || now != want {
            return Err(format!("the game's code at {rva:08X} isn't the expected one"));
        }
    }
    Ok(())
}

pub fn cap(bucket: Bucket) -> i64 {
    if bucket == Bucket::Wallet { WALLET_CAP } else { BANK_CAP }
}

/// The new quantity of the first stack when `add` is added to a bucket the game counts as
/// holding `now`, with the first stack holding `qty`; capped at the bucket's limit. Nothing
/// below one is ever written (an emptied item may be deleted by the game).
pub fn plan_add(bucket: Bucket, now: i64, add: i64, qty: i64) -> Result<(i64, i64), Outcome> {
    if add < 1 {
        return Err(Outcome::Invalid);
    }
    let limit = cap(bucket);
    if now >= limit {
        return Err(Outcome::AtLimit);
    }
    let target = now.saturating_add(add).min(limit);
    let new_qty = qty.checked_add(target - now).ok_or(Outcome::Invalid)?;
    if new_qty < 1 {
        return Err(Outcome::Invalid);
    }
    Ok((target, new_qty))
}

/// The amounts the "custom" row steps through.
pub const STEPS: [i64; 11] =
    [100, 500, 1_000, 5_000, 10_000, 25_000, 50_000, 100_000, 500_000, 1_000_000, 10_000_000];

pub fn step_index(i: usize, dir: i32) -> usize {
    (i as i64 + i64::from(dir)).clamp(0, STEPS.len() as i64 - 1) as usize
}

pub fn dollars(v: i64) -> String {
    let s = v.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("{}${out}", if v < 0 { "-" } else { "" })
}

// ---- the game ---------------------------------------------------------------------------------

#[derive(Default)]
struct State {
    base: u64,
    checked: Option<Result<(), String>>,
    faulted: bool,
}

static STATE: Mutex<State> = Mutex::new(State { base: 0, checked: None, faulted: false });

fn peek(address: u64, out: &mut [u8]) -> bool {
    if address < 0x1_0000 {
        return false;
    }
    let mut read = 0;
    // SAFETY: our own process, a buffer of ours; an unreadable address makes the call fail.
    let ok = unsafe {
        ReadProcessMemory(GetCurrentProcess(), address as *const c_void, out.as_mut_ptr().cast(), out.len(), &mut read)
    };
    ok != 0 && read == out.len()
}

fn peek_u32(a: u64) -> Option<u32> {
    let mut b = [0; 4];
    peek(a, &mut b).then(|| u32::from_le_bytes(b))
}

fn peek_u64(a: u64) -> Option<u64> {
    let mut b = [0; 8];
    peek(a, &mut b).then(|| u64::from_le_bytes(b))
}

fn poke_i64(a: u64, v: i64) -> bool {
    let mut written = 0;
    let b = v.to_le_bytes();
    // SAFETY: as `peek`; a page that can't be written makes the call fail.
    let ok = unsafe {
        WriteProcessMemory(GetCurrentProcess(), a as *const c_void, b.as_ptr().cast(), 8, &mut written)
    };
    ok != 0 && written == 8
}

/// Remembers the image's base for the checks and calls; says whether it is this build.
pub fn bind(base: usize) -> Result<(), String> {
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    s.base = base as u64;
    let r = verify(&mut |rva, out| peek(base as u64 + rva, out));
    if let Err(e) = &r {
        tracing::info!("money: locked: {e}");
    }
    s.checked = Some(r.clone());
    r
}

fn ready_state() -> Result<u64, Outcome> {
    let s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if s.faulted {
        return Err(Outcome::Faulted);
    }
    match s.checked {
        Some(Ok(())) if s.base != 0 => Ok(s.base),
        _ => Err(Outcome::Unsupported),
    }
}

fn fault(what: &str) -> Outcome {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).faulted = true;
    tracing::warn!("money: {what} faulted; cash editing is off for this session");
    Outcome::Faulted
}

/// Whether editing was switched off by a fault.
pub fn is_off() -> bool {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).faulted
}

type Win64Fn = usize;

#[repr(C)]
struct Scan {
    lookup: usize,
    count: u32,
    items: [u64; 8],
}

#[repr(C, align(16))]
struct Callback {
    payload: [u64; 10],
    invoke: usize,
    copy: usize,
    destroy: usize,
}

/// The game's callback for each inventory element: the cash items of its list.
extern "win64" fn collect_item(payload: *mut c_void, element: u64, variant: u32) -> u32 {
    // SAFETY: runs inside a guarded call, as the game calls it with the payload we gave.
    unsafe {
        let scan = &mut *(std::ptr::read_volatile(payload as *const *mut Scan));
        let list = std::ptr::read_volatile((element + 0x08) as *const u64);
        let count = std::ptr::read_volatile((element + 0x10) as *const u16);
        let lookup: extern "win64" fn(u64, u16, u32, u32) -> u64 = std::mem::transmute(scan.lookup);
        let item = lookup(list, count, MONEY_ITEM, variant);
        if item != 0 && scan.count < 8 {
            scan.items[scan.count as usize] = item;
            scan.count += 1;
        }
    }
    1
}

#[repr(C)]
struct Call {
    base: u64,
    a: u64,
    b: u64,
    scan: *mut Scan,
}

extern "win64" fn body_balance(arg: *mut c_void) -> u64 {
    // SAFETY: guarded; `a` is a getter's RVA in the verified image.
    unsafe {
        let c = &*(arg as *const Call);
        let f: extern "win64" fn() -> i64 = std::mem::transmute((c.base + c.a) as usize);
        f() as u64
    }
}

extern "win64" fn body_ped(arg: *mut c_void) -> u64 {
    // SAFETY: guarded: raw reads of the game's own pointers.
    unsafe {
        let c = &*(arg as *const Call);
        let info = std::ptr::read_volatile((c.base + INFO_RVA) as *const u64);
        if info == 0 {
            return 0;
        }
        let handle = std::ptr::read_volatile((info + PED_HANDLE_OFF) as *const u32);
        if handle == 0 {
            return 0;
        }
        let f: extern "win64" fn(u32) -> u64 = std::mem::transmute((c.base + ENTITY_FROM_HANDLE_RVA) as usize);
        f(handle)
    }
}

/// 0 ok, 1 inventory not ready, 2 currency unknown.
extern "win64" fn body_collect(arg: *mut c_void) -> u64 {
    // SAFETY: guarded: the game's own functions at their verified places.
    unsafe {
        let c = &*(arg as *const Call);
        let (ped, hash) = (c.a, c.b as u32);
        let id = std::ptr::read_volatile((ped + 0x0C) as *const u32);
        let storage = std::ptr::read_volatile((ped + 0x10) as *const u64);
        let ready: extern "win64" fn(u32, u64) -> u32 = std::mem::transmute((c.base + READY_RVA) as usize);
        if ready(id, storage) == 0 {
            return 1;
        }
        let def_fn: extern "win64" fn(u32) -> *mut c_void = std::mem::transmute((c.base + CURRENCY_DEF_RVA) as usize);
        let def = def_fn(hash);
        if def.is_null() {
            return 2;
        }
        let mut cb = Callback {
            payload: [0; 10],
            invoke: collect_item as *const () as usize,
            copy: (c.base + COPY16_RVA) as usize,
            destroy: (c.base + NOOP_RVA) as usize,
        };
        cb.payload[0] = c.scan as u64;
        let each: extern "win64" fn(u64, *mut c_void, *mut Callback) = std::mem::transmute((c.base + FOR_EACH_RVA) as usize);
        each(ped, def, &mut cb);
        0
    }
}

extern "win64" fn body_hud(arg: *mut c_void) -> u64 {
    // SAFETY: guarded; the four values are in the call record (`a`, `b`, then the scan's items).
    unsafe {
        let c = &*(arg as *const Call);
        let v = &*(c.scan as *const [i64; 4]);
        let f: extern "win64" fn(i64, i64, i64, i64) = std::mem::transmute((c.base + HUD_RVA) as usize);
        f(v[0], v[1], v[2], v[3]);
        1
    }
}

fn run(body: extern "win64" fn(*mut c_void) -> u64, call: &mut Call) -> Option<u64> {
    // SAFETY: the bodies above are guarded-safe (no destructors) and take a `Call`.
    unsafe { crate::guard::call(body as Win64Fn, (call as *mut Call).cast()) }
}

fn balance(base: u64, rva: u64) -> Result<i64, Outcome> {
    let mut c = Call { base, a: rva, b: 0, scan: std::ptr::null_mut() };
    run(body_balance, &mut c).map(|v| v as i64).ok_or_else(|| fault("a balance getter"))
}

/// Wallet, bank, stash, total, as the game's own getters give them.
pub fn balances() -> Result<[i64; 4], Outcome> {
    let base = ready_state()?;
    player(base)?;
    Ok([balance(base, CASH_RVA)?, balance(base, BANK_RVA)?, balance(base, STASH_RVA)?, balance(base, TOTAL_RVA)?])
}

fn player(base: u64) -> Result<u64, Outcome> {
    let mut c = Call { base, a: 0, b: 0, scan: std::ptr::null_mut() };
    match run(body_ped, &mut c) {
        None => Err(fault("the player lookup")),
        Some(0) => Err(Outcome::NoPlayer),
        Some(p) => Ok(p),
    }
}

fn collect(base: u64, ped: u64, bucket: Bucket) -> Result<Scan, Outcome> {
    let mut scan = Scan { lookup: (base + ITEM_LOOKUP_RVA) as usize, count: 0, items: [0; 8] };
    let mut c = Call { base, a: ped, b: u64::from(BUCKET_HASH[bucket as usize]), scan: &raw mut scan };
    match run(body_collect, &mut c) {
        None => Err(fault("the inventory walk")),
        Some(0) => Ok(scan),
        Some(_) => Err(Outcome::NotReady),
    }
}

/// Adds `amount` to a bucket (capped at its limit); the new balance as the game reports it.
pub fn add(bucket: Bucket, amount: i64) -> Result<(i64, i64), Outcome> {
    let base = ready_state()?;
    if bucket == Bucket::Stash {
        return Err(Outcome::Invalid);
    }
    let ped = player(base)?;
    let scan = collect(base, ped, bucket)?;
    if scan.count == 0 {
        return Err(Outcome::NoCashItem);
    }
    // Every stack must be what we think it is before a byte is written.
    let mut q = [0i64; 8];
    for k in 0..scan.count as usize {
        let item = scan.items[k];
        let ok = peek_u64(item + DEF_OFF)
            .filter(|&d| d != 0)
            .and_then(|d| peek_u32(d + DEF_HASH_OFF))
            .is_some_and(|t| t == MONEY_ITEM);
        match (ok, peek_u64(item + QTY_OFF)) {
            (true, Some(v)) if (v as i64) >= 0 && (v as i64) <= 1_000_000_000_000 => q[k] = v as i64,
            _ => {
                tracing::warn!("money: blocked: a cash item failed its checks");
                return Err(Outcome::Invalid);
            }
        }
    }
    let getter = if bucket == Bucket::Wallet { CASH_RVA } else { BANK_RVA };
    let now = balance(base, getter)?;
    let (target, new_qty) = plan_add(bucket, now, amount, q[0])?;
    let first = scan.items[0] + QTY_OFF;
    if !poke_i64(first, new_qty) {
        return Err(fault("the balance write"));
    }
    // Read back: the item holds what was written, and the game's getters report it.
    if peek_u64(first) != Some(new_qty as u64) {
        return Err(fault("the read-back"));
    }
    let cash = balance(base, CASH_RVA)?;
    let bank = balance(base, BANK_RVA)?;
    let stash = balance(base, STASH_RVA)?;
    let total = balance(base, TOTAL_RVA)?;
    let after = if bucket == Bucket::Wallet { cash } else { bank };
    // The "wallet updated" message is only posted for the wallet: after a bank change it made
    // the screens show about double (Kerosene, 2026-12-05), so the bank is left to the game.
    let mut hud = false;
    if bucket == Bucket::Wallet {
        let mut vals = [total, cash, stash, bank];
        let mut c = Call { base, a: 0, b: 0, scan: vals.as_mut_ptr().cast() };
        hud = run(body_hud, &mut c).is_some();
        if !hud {
            fault("the HUD update");
        }
    }
    tracing::info!(
        "money: {:?} +{amount}: stack {} -> {new_qty}; game now cash {cash} bank {bank} stash {stash}; wanted {target}, game says {after}; HUD {}",
        bucket,
        q[0],
        if hud { "posted" } else { "not posted" }
    );
    Ok((now, after))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake image: only the header and the twelve signatures.
    fn image(stamp: u32, size: u32) -> impl FnMut(u64, &mut [u8]) -> bool {
        move |rva, out| {
            let mut mem = std::collections::HashMap::<u64, u8>::new();
            let put = |m: &mut std::collections::HashMap<u64, u8>, at: u64, b: &[u8]| {
                for (i, v) in b.iter().enumerate() {
                    m.insert(at + i as u64, *v);
                }
            };
            put(&mut mem, 0x3C, &0x80u32.to_le_bytes());
            put(&mut mem, 0x80 + 8, &stamp.to_le_bytes());
            put(&mut mem, 0x80 + 0x18 + 0x38, &size.to_le_bytes());
            for (r, b) in SIGS {
                put(&mut mem, u64::from(r), &b);
            }
            for (i, o) in out.iter_mut().enumerate() {
                match mem.get(&(rva + i as u64)) {
                    Some(v) => *o = *v,
                    None => return false,
                }
            }
            true
        }
    }

    #[test]
    fn the_right_image_passes() {
        assert_eq!(verify(&mut image(BUILD_STAMP, IMAGE_SIZE)), Ok(()));
    }

    #[test]
    fn another_timestamp_or_size_is_refused() {
        assert!(verify(&mut image(BUILD_STAMP + 1, IMAGE_SIZE)).unwrap_err().contains("1.0.2.1"));
        assert!(verify(&mut image(BUILD_STAMP, IMAGE_SIZE + 0x1000)).is_err());
    }

    #[test]
    fn one_wrong_signature_byte_is_refused() {
        let mut good = image(BUILD_STAMP, IMAGE_SIZE);
        let bad_rva = u64::from(SIGS[5].0);
        let mut read = |rva: u64, out: &mut [u8]| {
            let ok = good(rva, out);
            if ok && rva == bad_rva {
                out[3] ^= 1;
            }
            ok
        };
        let e = verify(&mut read).unwrap_err();
        assert!(e.contains(&format!("{:08X}", SIGS[5].0)), "{e}");
    }

    #[test]
    fn an_unreadable_image_is_refused() {
        assert!(verify(&mut |_, _| false).is_err());
    }

    #[test]
    fn wallet_add_is_capped_at_20000() {
        assert_eq!(plan_add(Bucket::Wallet, 18_000, 5_000, 18_000), Ok((20_000, 20_000)));
        assert_eq!(plan_add(Bucket::Wallet, 1_000, 5_000, 1_000), Ok((6_000, 6_000)));
        assert_eq!(plan_add(Bucket::Wallet, 20_000, 5_000, 20_000), Err(Outcome::AtLimit));
    }

    #[test]
    fn bank_add_changes_the_first_stack_by_the_difference() {
        // the game counts 500 more than the first stack holds (other stacks / extra)
        assert_eq!(plan_add(Bucket::Bank, 10_500, 1_000, 10_000), Ok((11_500, 11_000)));
        assert_eq!(plan_add(Bucket::Bank, BANK_CAP - 10, 100_000, 5), Ok((BANK_CAP, 15)));
    }

    #[test]
    fn nothing_that_could_empty_or_overflow_is_applied() {
        assert_eq!(plan_add(Bucket::Bank, 0, 0, 5), Err(Outcome::Invalid));
        assert_eq!(plan_add(Bucket::Bank, 0, -5, 5), Err(Outcome::Invalid));
        assert_eq!(plan_add(Bucket::Bank, 10, 5, -100), Err(Outcome::Invalid));
        assert_eq!(plan_add(Bucket::Bank, i64::MAX - 1, i64::MAX, 0), Err(Outcome::AtLimit));
        assert_eq!(plan_add(Bucket::Bank, 0, i64::MAX, i64::MAX), Err(Outcome::Invalid));
    }

    #[test]
    fn steps_stay_in_range_and_dollars_read_well() {
        assert_eq!(step_index(0, -1), 0);
        assert_eq!(step_index(STEPS.len() - 1, 1), STEPS.len() - 1);
        assert_eq!(step_index(2, 1), 3);
        assert_eq!(dollars(0), "$0");
        assert_eq!(dollars(1_000), "$1,000");
        assert_eq!(dollars(1_234_567), "$1,234,567");
        assert_eq!(dollars(-5_000), "-$5,000");
    }
}
