//! The title's script natives, found in the mapped image and called the way its script VM calls
//! them.
//!
//! How (learned from read-only copies, none of their code): Kerosene (ACDevkit, MIT) runs on its
//! ViceHook SDK, which binds each native's 64-bit id to its handler in the running game (its
//! `research/larp/NOTES.md`: "the native handler scan finds 6,820 natives", PLAYER_PED_ID at
//! +0x4504480, ViceHook's tick hook on it) and passes arguments as 8-byte cells (`types.h`:
//! entities are 16-byte references, a vector is x,y in one cell and z in the next). El1xr's
//! VIctory fork (GPL-3.0, `modmenu/natives.rs`) describes the handlers' shape, which this scan
//! follows: every handler starts
//!
//! ```text
//! push rsi ; push rdi ; [push rbx ;] sub rsp, N
//! cmp dword ptr [rcx+10h], 0      ; 83 79 10 00: the call context's argument count
//! mov rsi, rcx ; js error         ; 78 xx (or 0F 88 rel32)
//! ...                             ; the global recursive native lock, the body, the unlock
//! error: mov rax, [rsi] ; mov rcx, <64-bit id> ; mov [rax], rcx
//! ```
//!
//! so the id in the error block names the handler, whose start is the unwind table's function
//! holding the compare. The call context is `args` (+0x00), `ret` (+0x08) and a signed count
//! (+0x10). Ids, names and signatures come from the GTA VI NativeDB (ScriptHook VI's
//! `native_table_full.json` for 1794606036, CC BY 4.0) as Kerosene's `natives.h` carries it.
//! Checked offline against the 1.0.2.1 executable: 6,805 handlers, none repeated, every id below
//! found.

use std::collections::HashMap;

/// Natives the bench calls: (name, id).
pub mod id {
    pub const PLAYER_PED_ID: u64 = 0x6471_F11F_F69D_8A77;
    pub const GET_CLOCK_HOURS: u64 = 0x3D4E_6E66_37D3_0DF7;
    pub const GET_CLOCK_MINUTES: u64 = 0x47DC_2440_B1E9_DDCE;
    pub const SET_CLOCK_TIME: u64 = 0x04D2_1127_C5AD_3A60;
    pub const PAUSE_CLOCK: u64 = 0x6D40_C881_B2E5_A6F3;
    pub const SET_WEATHER_TYPE: u64 = 0x01F6_A4A5_A6E8_B0E5;
    pub const SET_WIND_SPEED: u64 = 0x23FB_5660_2FF3_D27D;
    /// MISC::SET_TIME_SCALE(float): handler 0x143E91720 (gamemem natives table, scan match).
    pub const SET_TIME_SCALE: u64 = 0xAF7A_B7A9_697D_509F;
    pub const SET_PED_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x20E1_0293_D13A_DD21;
    pub const SET_SCENARIO_PED_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x5E3F_C767_85AA_9EBC;
    pub const SET_AMBIENT_PED_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x1DF5_91DA_54F2_AAC0;
    pub const SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x03D8_4ECC_9F9C_8B14;
    pub const SET_RANDOM_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x6F1E_15F3_E06E_2BBB;
    pub const SET_PARKED_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0xC729_E2B5_0120_5689;
    pub const SET_CREATE_RANDOM_COPS: u64 = 0xFDB2_AC92_EFD1_974D;
    pub const SET_RANDOM_BOATS: u64 = 0xB1C9_2478_0BB2_BB92;
    pub const SET_MAX_WANTED_LEVEL: u64 = 0x11DC_91E6_D75B_42D3;
    pub const CLEAR_AREA: u64 = 0x1588_2A4E_C477_D569;
    pub const GET_IS_LOADING_SCREEN_ACTIVE: u64 = 0x6F9A_64F3_8E2B_40A7;
    pub const IS_SCREEN_FADED_IN: u64 = 0x0430_B50D_C806_5BD9;
    pub const GET_ENTITY_COORDS: u64 = 0x6C66_0BB2_5792_A0F9;
    pub const GET_ENTITY_HEADING: u64 = 0x91D0_AAF8_3DCF_226A;
    pub const SET_ENTITY_COORDS: u64 = 0xF9F5_FD94_F97B_C258;
    pub const SET_ENTITY_COORDS_NO_OFFSET: u64 = 0x53E2_5C7A_DC65_CCAE;
    pub const SET_ENTITY_HEADING: u64 = 0xBA3B_9AE4_30D4_63F9;
    pub const SET_ENTITY_INVINCIBLE: u64 = 0x3BD9_0347_5A3C_78C9;
    pub const FREEZE_ENTITY_POSITION: u64 = 0x294E_68AB_8261_0485;
    pub const SET_ENTITY_VISIBLE: u64 = 0x37B2_7ED0_E86B_4B03;
    pub const SET_ENTITY_COLLISION: u64 = 0xF6BA_C473_0990_7DF6;
    pub const REQUEST_COLLISION_AT_COORD: u64 = 0x9D5F_CC36_F5C8_DF0E;
    pub const SET_FOCUS_POS_AND_VEL: u64 = 0x99BA_BF1D_DA09_1077;
    pub const CLEAR_FOCUS: u64 = 0x1B6C_1041_7933_5083;
    pub const CREATE_CAMERA: u64 = 0x15B9_93B9_A832_0786;
    pub const DESTROY_CAM: u64 = 0x2802_AEBA_B198_1F49;
    pub const DOES_CAM_EXIST: u64 = 0x89B0_28FB_EAC5_2BA8;
    pub const SET_CAM_COORD: u64 = 0x611B_6219_0611_82BE;
    pub const SET_CAM_ROT: u64 = 0xF528_78E6_9C20_597E;
    pub const SET_CAM_FOV: u64 = 0x7726_2BD6_D899_91A6;
    pub const SET_CAM_ACTIVE: u64 = 0x9EC7_FF37_78D6_A435;
    pub const RENDER_SCRIPT_CAMS: u64 = 0x1B6B_D1B0_CCD7_EE98;
    pub const IS_CAM_RENDERING: u64 = 0x3AC9_2C60_BBEA_0759;
    pub const GET_FINAL_RENDERED_CAM_COORD: u64 = 0x13D4_BE90_ACAD_1FDA;
    pub const GET_FINAL_RENDERED_CAM_ROT: u64 = 0x7A22_D935_9FD9_7A42;
    pub const GET_GAMEPLAY_CAM_COORD: u64 = 0xF467_A691_A6AC_DFDF;
    pub const GET_GAMEPLAY_CAM_ROT: u64 = 0xA7D6_A859_FDAD_2D4A;

    /// For `drive` steps only ([`DRIVE`]): a scenario without one does not need them.
    /// `SET_PED_INTO_VEHICLE(ped, vehicle, seat)`: seat -1 the driver's.
    pub const SET_PED_INTO_VEHICLE: u64 = 0x61E3_F9C2_08A4_F29D;
    /// `TASK_VEHICLE_DRIVE_WANDER(ped, vehicle, speed, driving flags, 0)`.
    pub const TASK_VEHICLE_DRIVE_WANDER: u64 = 0x62CC_82FF_B7FE_BD6A;
    /// `SET_VEHICLE_FORWARD_SPEED(vehicle, speed, bool)`.
    pub const SET_VEHICLE_FORWARD_SPEED: u64 = 0x60ED_0918_0606_D50B;
    /// `SET_VEHICLE_ENGINE_ON(vehicle, on, at once, bool)`.
    pub const SET_VEHICLE_ENGINE_ON: u64 = 0x3465_D187_49B3_05EB;
    /// `GET_PED_IN_VEHICLE_SEAT(vehicle, seat)`: the ped's reference, zero for an empty seat.
    pub const GET_PED_IN_VEHICLE_SEAT: u64 = 0x8F49_AC99_44BF_22DD;
    /// `GET_ENTITY_MODEL(entity)`: the 64-bit model.
    pub const GET_ENTITY_MODEL: u64 = 0x6DEF_2C9A_2589_560C;
    /// `IS_THIS_MODEL_A_...(model)`.
    pub const IS_THIS_MODEL_A_CAR: u64 = 0x5385_2E42_645E_00E9;
    pub const IS_THIS_MODEL_A_BOAT: u64 = 0xA48B_C4EA_8663_0383;
    pub const IS_THIS_MODEL_A_HELI: u64 = 0x6241_EB3F_464A_92E9;
    pub const IS_THIS_MODEL_A_PLANE: u64 = 0x5350_7852_9427_C5E3;
    /// `TASK_LEAVE_VEHICLE(ped, vehicle, flags, entity, any, int)`.
    pub const TASK_LEAVE_VEHICLE: u64 = 0x5B6F_41FD_2C24_319E;
    pub const DRIVE: &[(&str, u64)] = &[
        ("GET_ENTITY_MODEL", GET_ENTITY_MODEL),
        ("IS_THIS_MODEL_A_CAR", IS_THIS_MODEL_A_CAR),
        ("IS_THIS_MODEL_A_BOAT", IS_THIS_MODEL_A_BOAT),
        ("IS_THIS_MODEL_A_HELI", IS_THIS_MODEL_A_HELI),
        ("IS_THIS_MODEL_A_PLANE", IS_THIS_MODEL_A_PLANE),
        ("TASK_LEAVE_VEHICLE", TASK_LEAVE_VEHICLE),
        ("GET_PED_IN_VEHICLE_SEAT", GET_PED_IN_VEHICLE_SEAT),
        ("SET_PED_INTO_VEHICLE", SET_PED_INTO_VEHICLE),
        ("TASK_VEHICLE_DRIVE_WANDER", TASK_VEHICLE_DRIVE_WANDER),
        ("SET_VEHICLE_FORWARD_SPEED", SET_VEHICLE_FORWARD_SPEED),
        ("SET_VEHICLE_ENGINE_ON", SET_VEHICLE_ENGINE_ON),
    ];

    /// The speedometer's (`crate::speedo`), read only: `GET_VEHICLE_ESTIMATED_MAX_SPEED(vehicle)`,
    /// metres a second.
    pub const GET_VEHICLE_ESTIMATED_MAX_SPEED: u64 = 0x6EAD_60F4_01AD_0CBB;
    /// `GET_ENTITY_HEIGHT_ABOVE_GROUND(entity, bool)`, metres.
    pub const GET_ENTITY_HEIGHT_ABOVE_GROUND: u64 = 0x5F70_9C16_F2C4_A451;
    /// Unnamed in the NativeDB, which guesses `IS_CUTSCENE_PLAYING()`.
    pub const IS_CUTSCENE_PLAYING: u64 = 0x5729_0336_25ED_A6F2;
    pub const SPEEDO: &[(&str, u64)] = &[
        ("GET_VEHICLE_ESTIMATED_MAX_SPEED", GET_VEHICLE_ESTIMATED_MAX_SPEED),
        ("GET_ENTITY_HEIGHT_ABOVE_GROUND", GET_ENTITY_HEIGHT_ABOVE_GROUND),
        ("_IS_CUTSCENE_PLAYING", IS_CUTSCENE_PLAYING),
    ];

    /// Every id above with its name, for the table and the log.
    pub const ALL: &[(&str, u64)] = &[
        ("PLAYER_PED_ID", PLAYER_PED_ID),
        ("GET_CLOCK_HOURS", GET_CLOCK_HOURS),
        ("GET_CLOCK_MINUTES", GET_CLOCK_MINUTES),
        ("SET_CLOCK_TIME", SET_CLOCK_TIME),
        ("PAUSE_CLOCK", PAUSE_CLOCK),
        ("SET_WEATHER_TYPE", SET_WEATHER_TYPE),
        ("SET_WIND_SPEED", SET_WIND_SPEED),
        ("SET_TIME_SCALE", SET_TIME_SCALE),
        ("SET_PED_DENSITY_MULTIPLIER_THIS_FRAME", SET_PED_DENSITY_MULTIPLIER_THIS_FRAME),
        ("SET_SCENARIO_PED_DENSITY_MULTIPLIER_THIS_FRAME", SET_SCENARIO_PED_DENSITY_MULTIPLIER_THIS_FRAME),
        ("_SET_AMBIENT_PED_DENSITY_MULTIPLIER_THIS_FRAME", SET_AMBIENT_PED_DENSITY_MULTIPLIER_THIS_FRAME),
        ("SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME", SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME),
        ("SET_RANDOM_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME", SET_RANDOM_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME),
        ("SET_PARKED_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME", SET_PARKED_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME),
        ("SET_CREATE_RANDOM_COPS", SET_CREATE_RANDOM_COPS),
        ("SET_RANDOM_BOATS", SET_RANDOM_BOATS),
        ("SET_MAX_WANTED_LEVEL", SET_MAX_WANTED_LEVEL),
        ("CLEAR_AREA", CLEAR_AREA),
        ("GET_IS_LOADING_SCREEN_ACTIVE", GET_IS_LOADING_SCREEN_ACTIVE),
        ("IS_SCREEN_FADED_IN", IS_SCREEN_FADED_IN),
        ("GET_ENTITY_COORDS", GET_ENTITY_COORDS),
        ("GET_ENTITY_HEADING", GET_ENTITY_HEADING),
        ("SET_ENTITY_COORDS", SET_ENTITY_COORDS),
        ("SET_ENTITY_COORDS_NO_OFFSET", SET_ENTITY_COORDS_NO_OFFSET),
        ("SET_ENTITY_HEADING", SET_ENTITY_HEADING),
        ("SET_ENTITY_INVINCIBLE", SET_ENTITY_INVINCIBLE),
        ("FREEZE_ENTITY_POSITION", FREEZE_ENTITY_POSITION),
        ("SET_ENTITY_VISIBLE", SET_ENTITY_VISIBLE),
        ("SET_ENTITY_COLLISION", SET_ENTITY_COLLISION),
        ("REQUEST_COLLISION_AT_COORD", REQUEST_COLLISION_AT_COORD),
        ("SET_FOCUS_POS_AND_VEL", SET_FOCUS_POS_AND_VEL),
        ("CLEAR_FOCUS", CLEAR_FOCUS),
        ("CREATE_CAMERA", CREATE_CAMERA),
        ("DESTROY_CAM", DESTROY_CAM),
        ("DOES_CAM_EXIST", DOES_CAM_EXIST),
        ("SET_CAM_COORD", SET_CAM_COORD),
        ("SET_CAM_ROT", SET_CAM_ROT),
        ("SET_CAM_FOV", SET_CAM_FOV),
        ("SET_CAM_ACTIVE", SET_CAM_ACTIVE),
        ("RENDER_SCRIPT_CAMS", RENDER_SCRIPT_CAMS),
        ("IS_CAM_RENDERING", IS_CAM_RENDERING),
        ("GET_FINAL_RENDERED_CAM_COORD", GET_FINAL_RENDERED_CAM_COORD),
        ("GET_FINAL_RENDERED_CAM_ROT", GET_FINAL_RENDERED_CAM_ROT),
        ("GET_GAMEPLAY_CAM_COORD", GET_GAMEPLAY_CAM_COORD),
        ("GET_GAMEPLAY_CAM_ROT", GET_GAMEPLAY_CAM_ROT),
    ];

    pub fn name(id: u64) -> &'static str {
        ALL.iter().chain(DRIVE).chain(SPEEDO).find(|n| n.1 == id).map_or("?", |n| n.0)
    }
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// What a scan found: id to handler offset in the image.
#[derive(Debug, Default)]
pub struct Scan {
    pub handlers: HashMap<u64, u32>,
    /// Ids seen at more than one handler (dropped).
    pub repeated: usize,
}

/// The id in a handler's error block at `at`: `mov rax, [r]` ; `mov rcx, imm64` ; `mov [rax], r`.
fn error_id(code: &[u8], at: usize) -> Option<u64> {
    let b = code.get(at..at + 16)?;
    let load = b[0] == 0x48 && b[1] == 0x8B && b[2] & 0xF8 == 0 && !matches!(b[2], 4 | 5);
    let movabs = b[3] == 0x48 && (0xB8..=0xBF).contains(&b[4]);
    let store = b[13] == 0x48 && b[14] == 0x89 && b[15] & 0xC7 == 0;
    (load && movabs && store).then(|| u64::from_le_bytes(b[5..13].try_into().unwrap_or_default()))
}

/// Finds the native handlers in `image`, a PE32+ image as mapped (offsets are RVAs).
pub fn scan(image: &[u8]) -> Result<Scan, String> {
    let pe = u32_at(image, 0x3C).ok_or("no PE header")? as usize;
    if image.get(pe..pe + 4) != Some(b"PE\0\0".as_slice()) || u16_at(image, pe + 0x18) != Some(0x20B) {
        return Err("not a PE32+ image".into());
    }
    let sections = u16_at(image, pe + 6).ok_or("no sections")? as usize;
    let opt_size = u16_at(image, pe + 0x14).ok_or("no optional header")? as usize;
    let opt = pe + 0x18;
    // The exception directory (index 3): the unwind table, sorted by function start.
    let pdata = (u32_at(image, opt + 0x88).ok_or("no unwind table")? as usize, u32_at(image, opt + 0x8C).ok_or("no unwind table")? as usize);
    if pdata.1 < 12 || pdata.0 + pdata.1 > image.len() {
        return Err("no unwind table".into());
    }
    let starts: Vec<(u32, u32)> = (0..pdata.1 / 12)
        .filter_map(|i| Some((u32_at(image, pdata.0 + i * 12)?, u32_at(image, pdata.0 + i * 12 + 4)?)))
        .collect();
    let function_start = |rva: u32| -> Option<u32> {
        let i = starts.partition_point(|s| s.0 <= rva).checked_sub(1)?;
        (rva < starts[i].1).then_some(starts[i].0)
    };
    let mut found: Vec<(u64, u32)> = Vec::new();
    for i in 0..sections {
        let s = opt + opt_size + i * 40;
        let size = u32_at(image, s + 8).ok_or("bad section table")? as usize;
        let va = u32_at(image, s + 12).ok_or("bad section table")? as usize;
        let flags = u32_at(image, s + 36).ok_or("bad section table")?;
        if flags & 0x2000_0000 == 0 || va >= image.len() {
            continue;
        }
        let text = &image[va..va + size.min(image.len() - va)];
        let mut at = 0;
        while let Some(off) = text[at..].windows(4).position(|w| w == [0x83, 0x79, 0x10, 0x00]) {
            let cmp = at + off;
            at = cmp + 1;
            let Some(tail) = text.get(cmp + 4..cmp + 15) else { break };
            let mut target = None;
            for k in 0..6 {
                if tail[k] == 0x78 {
                    target = Some((cmp + 4 + k + 2) as isize + tail[k + 1] as i8 as isize);
                    break;
                }
                if tail[k] == 0x0F && tail[k + 1] == 0x88 {
                    let rel = i32::from_le_bytes(tail[k + 2..k + 6].try_into().unwrap_or_default());
                    target = Some((cmp + 4 + k + 6) as isize + rel as isize);
                    break;
                }
            }
            let Some(id) = target.and_then(|t| usize::try_from(t).ok()).and_then(|t| error_id(text, t)) else {
                continue;
            };
            let rva = (va + cmp) as u32;
            if let Some(start) = function_start(rva).filter(|&s| rva - s <= 0x20) {
                found.push((id, start));
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    let mut scan = Scan::default();
    let mut k = 0;
    while k < found.len() {
        let run = found[k..].iter().take_while(|n| n.0 == found[k].0).count();
        if run == 1 {
            scan.handlers.insert(found[k].0, found[k].1);
        } else {
            scan.repeated += 1;
        }
        k += run;
    }
    if scan.handlers.is_empty() {
        return Err("no native handler shape in the code".into());
    }
    Ok(scan)
}

/// A call context as the handlers read it.
#[repr(C)]
struct Context {
    args: *mut u64,
    ret: *mut u64,
    count: i32,
    pad: u32,
    /// Room after the count (GTA V keeps vector fix-ups there); zero.
    rest: [u64; 12],
}

/// The most argument cells a call passes.
pub const MAX_CELLS: usize = 32;

/// Argument or result cells, 16-byte aligned: handlers move vectors and entities (two cells)
/// with vector loads and stores.
#[repr(C, align(16))]
struct Cells([u64; MAX_CELLS]);

/// Calls the handler at `entry` with `args`; returns its first four result cells.
///
/// # Safety
/// `entry` is a native handler of the mapped title, called on the title's script thread (inside
/// a native call the title's scripts make), with the cells that native takes.
pub unsafe fn invoke(entry: usize, args: &[u64]) -> [u64; 4] {
    let mut cells = Cells([0; MAX_CELLS]);
    let n = args.len().min(MAX_CELLS);
    cells.0[..n].copy_from_slice(&args[..n]);
    let mut ret = Cells([0; MAX_CELLS]);
    let mut ctx = Context { args: cells.0.as_mut_ptr(), ret: ret.0.as_mut_ptr(), count: n as i32, pad: 0, rest: [0; 12] };
    // SAFETY: the caller's promise: a handler, which takes its context in rcx (win64).
    unsafe {
        let handler: unsafe extern "win64" fn(*mut Context) = std::mem::transmute(entry);
        handler(&raw mut ctx);
    }
    [ret.0[0], ret.0[1], ret.0[2], ret.0[3]]
}

/// Arguments, cell by cell.
#[derive(Default, Clone)]
pub struct Args(pub Vec<u64>);

impl Args {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn int(mut self, v: i32) -> Self {
        self.0.push(v as i64 as u64);
        self
    }
    pub fn uint(mut self, v: u32) -> Self {
        self.0.push(u64::from(v));
        self
    }
    pub fn float(mut self, v: f32) -> Self {
        self.0.push(u64::from(v.to_bits()));
        self
    }
    pub fn bool(mut self, v: bool) -> Self {
        self.0.push(u64::from(v));
        self
    }
    /// A vector: x and y in one cell, z in the next.
    pub fn vec3(mut self, [x, y, z]: [f32; 3]) -> Self {
        self.0.push(u64::from(x.to_bits()) | u64::from(y.to_bits()) << 32);
        self.0.push(u64::from(z.to_bits()));
        self
    }
    pub fn u64(mut self, v: u64) -> Self {
        self.0.push(v);
        self
    }
    /// An entity reference (two cells).
    pub fn entity(mut self, e: [u64; 2]) -> Self {
        self.0.extend(e);
        self
    }
}

/// A vector result.
pub fn as_vec3(r: [u64; 4]) -> [f32; 3] {
    let f = |v: u64| f32::from_bits(v as u32);
    [f(r[0]), f(r[0] >> 32), f(r[1])]
}

/// RAGE's 32-bit name hash (Jenkins one-at-a-time over the lower-case name).
pub fn joaat(name: &str) -> u32 {
    let mut h: u32 = 0;
    for b in name.bytes() {
        h = h.wrapping_add(u32::from(b.to_ascii_lowercase()));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joaat_matches_known_hashes() {
        // GTA V's player model and a weather name, as their scripts carry them.
        assert_eq!(joaat("PLAYER_ZERO"), 0xD7114C9);
        assert_eq!(joaat("extrasunny"), 0x97AA0A79);
    }

    #[test]
    fn vectors_pack_into_two_cells() {
        let a = Args::new().vec3([1.0, 2.0, 3.0]).0;
        assert_eq!(as_vec3([a[0], a[1], 0, 0]), [1.0, 2.0, 3.0]);
    }

    /// A stand-in handler with the real convention: writes its two arguments' sum.
    unsafe extern "win64" fn add(ctx: *mut Context) {
        // SAFETY: `invoke` passes a valid context with two cells.
        unsafe {
            let c = &*ctx;
            assert_eq!(c.count, 2);
            *c.ret = *c.args + *c.args.add(1);
        }
    }

    #[test]
    fn invoke_passes_cells_and_reads_the_result() {
        // SAFETY: `add` follows the handler contract.
        let r = unsafe { invoke(add as *const () as usize, &[40, 2]) };
        assert_eq!(r, [42, 0, 0, 0]);
    }

    #[test]
    fn scan_finds_a_synthetic_handler() {
        // Headers, one code section at 0x1000 with one handler, an unwind entry for it.
        let mut img = vec![0u8; 0x3000];
        let pe = 0x80;
        img[0x3C..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
        img[pe..pe + 4].copy_from_slice(b"PE\0\0");
        img[pe + 6..pe + 8].copy_from_slice(&1u16.to_le_bytes());
        img[pe + 0x14..pe + 0x16].copy_from_slice(&0xF0u16.to_le_bytes());
        img[pe + 0x18..pe + 0x1A].copy_from_slice(&0x20Bu16.to_le_bytes());
        let opt = pe + 0x18;
        let s = opt + 0xF0;
        img[s + 8..s + 12].copy_from_slice(&0x1000u32.to_le_bytes());
        img[s + 12..s + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        img[s + 36..s + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
        let mut code = vec![0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xCE, 0x78, 0x01, 0xC3];
        code.extend([0x48, 0x8B, 0x06, 0x48, 0xB9]);
        code.extend(0x6471_F11F_F69D_8A77u64.to_le_bytes());
        code.extend([0x48, 0x89, 0x08, 0xC3]);
        img[0x1000..0x1000 + code.len()].copy_from_slice(&code);
        img[0x2000..0x2004].copy_from_slice(&0x1000u32.to_le_bytes());
        img[0x2004..0x2008].copy_from_slice(&((0x1000 + code.len()) as u32).to_le_bytes());
        img[opt + 0x88..opt + 0x8C].copy_from_slice(&0x2000u32.to_le_bytes());
        img[opt + 0x8C..opt + 0x90].copy_from_slice(&12u32.to_le_bytes());
        let found = scan(&img).unwrap();
        assert_eq!(found.handlers.get(&id::PLAYER_PED_ID), Some(&0x1000));
    }
}
