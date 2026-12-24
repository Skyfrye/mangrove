//! The NVIDIA driver's shader heap setting for this program, written by
//! the program itself, only with `LARP_NV_PROFILE=1` ([`wanted`]). The
//! launcher passes 1 on NVIDIA cards (all sizes since 12-11, Smooth Motion off; BACKLOG
//! 1r: build 33, the first with no profile, was removed from a 5080 tester's
//! card after 656 s with no page fault and no TDR, the 12-06 no-profile
//! crash's signature; builds 26 and 29 with the profile ran 1031 and 709 s
//! clean) and 0 on the others; the game alone, with the switch unset, reads
//! and writes nothing. What the start found is said in the pipeline lines
//! and at a removal ([`heap_state`]).
//!
//! Off by default on 10 GB and less (2026-12-10, item 1j): being in ANY driver profile, even
//! an empty one, makes the driver load its Smooth Motion layer
//! (`NvPresent64.dll`) and CUDA into the process, which take ~630 MB of the
//! card and ~170 MB of shared memory at the first swap chain and grow in the
//! world (`larp swapprobe` under test names; the game with no profile:
//! -700..-1050 MB, same frame time, two runs clean on the driver's default
//! shader heap). So by default nothing here reads or writes the database
//! at the start, and the launcher starts the game under a file name no
//! profile has (`play.rs`, `mangrove-run`). `larp nvprofile` without
//! `--write` only reads which profile the program's path is in.
//!
//! NVIDIA's Windows driver keeps settings per application in profiles (its
//! driver settings database, by the program's file name) and applies a
//! process's profile to it. Setting [`SETTING`] is not in NVAPI's header:
//! it is the address space the driver reserves for its shader heap, in
//! bytes (a multiple of 64 KiB; 0 is the driver's default, 512 MB for
//! D3D12, which "requires additional space for DXR shaders"). At 1 GiB
//! ([`HEAP_MIN`]) or more the title under the layer runs; below, it is
//! reported to crash on that driver. Until now
//! each user set it by hand with NVIDIA Profile Inspector (a profile, the
//! setting, the program added to it). Those steps are made here through
//! NVAPI's driver settings calls, before the host device is made:
//!
//! - The profile is the one the driver has for this program's path
//!   (`NvAPI_DRS_FindApplicationByName`): one a user made by hand is kept
//!   and used. With none, the program's file name is put into a profile of
//!   our own ([`PROFILE`]), made if it is not there, so a renamed program
//!   gets its own entry in the same profile.
//! - The value the profile has is raised to [`heap_min`] where it is less,
//!   and kept where it is that or more (a user's 2 GiB stays 2 GiB): it is
//!   a size, not a set of bits, so nothing is OR-ed into it. The database
//!   is saved only when the profile or the value changed: every start
//!   after the first reads and writes nothing more.
//! - The change is the user's driver configuration: it stays when the
//!   program is gone, and is undone by deleting the profile (Profile
//!   Inspector, or the driver's own settings program).
//!
//! - Writing the database needs administrator rights: NVAPI refuses
//!   `NvAPI_DRS_SetSetting` to a user without them with
//!   `NVAPI_INVALID_USER_PRIVILEGE` (-137, `nvapi_lite_common.h`), and the
//!   game is not started as administrator. So the steps are also the
//!   command `larp nvprofile` ([`command`]), whose exit code says whether
//!   it needs those rights; the Windows package's `configure.cmd` runs it
//!   as the user and, where it says so, again as administrator (one prompt
//!   of Windows'), before the game is ever started. At each start the game
//!   takes the same steps ([`apply`]): with the setting there they read and
//!   write nothing.
//!
//! Not known: whether a write takes effect in the process that made it
//! (the driver may have read the profile already), so the line of a write
//! says that the next start has it for certain. Nothing is done under Wine,
//! whose driver has no such database, nor where the driver is not NVIDIA's.
//!
//! The same steps raise the driver's shader disk cache's size in the
//! profile ([`SIZE_SETTING`], `PS_SHADERDISKCACHE_MAX_SIZE_ID` of NVAPI's
//! `NvApiDriverSettings.h`, in MB, 0x4000 = 16 GiB by default) to
//! [`cache_target_mb`], never lowering it. The driver's cache for one
//! program (`%LOCALAPPDATA%\NVIDIA\DXCache`) stood at exactly 16 GiB here,
//! filled by the title's first start (some 84,000 pipelines compiled); a
//! pipeline the driver no longer has is compiled again when it is created
//! from our blob, on the draw path, and testers' freezes were such
//! creations (seconds each). NVIDIA's own settings program shows the size
//! among its global settings only: whether the driver takes it from a
//! program's profile is not known, so the global profile's value is said
//! beside it.

use std::ffi::c_void;

/// NVAPI's driver settings functions, by their numbers for
/// `nvapi_QueryInterface` (`nvapi_interface.h`).
const CREATE_SESSION: u32 = 0x0694_D52E;
const DESTROY_SESSION: u32 = 0xDAD9_CFF8;
const LOAD_SETTINGS: u32 = 0x375D_BD6B;
const SAVE_SETTINGS: u32 = 0xFCBC_7E14;
const CREATE_PROFILE: u32 = 0xCC17_6068;
const FIND_PROFILE_BY_NAME: u32 = 0x7E4A_9A0B;
const CREATE_APPLICATION: u32 = 0x4347_A9DE;
const FIND_APPLICATION_BY_NAME: u32 = 0xEEE5_66B2;
const SET_SETTING: u32 = 0x577D_D202;
const GET_SETTING: u32 = 0x73BF_8338;
const GET_CURRENT_GLOBAL_PROFILE: u32 = 0x617B_FF9F;

/// The setting: the shader heap's address space in bytes.
const SETTING: u32 = 0x001A_BC0F;
/// The least value the title under the layer runs with: 1 GiB.
#[cfg_attr(not(test), allow(dead_code))]
const HEAP_MIN: u32 = 0x4000_0000;
/// The value the profile is raised to by default: 2 GiB (0x80000000, a
/// value NVIDIA's settings tools offer). 12-19: the 12 GB RTX 40 testers'
/// cards were removed after 1.8-5.2 hours of play at 1 GiB with no page
/// fault, no TDR and no Windows event, the signature of the 12-06 crash on
/// the driver's 512 MB default; the sessions with the same pipeline counts
/// that ended in under an hour ran clean. The size is the heap's address
/// space: the 12-10 test names measured no card memory for it (an empty
/// profile cost the same as the 1 GiB one).
const HEAP_DEFAULT: u32 = 0x8000_0000;

/// The least shader heap the profile is given, in bytes:
/// `LARP_NV_SHADER_HEAP_MB` in MB (2,048 by default, 1,024 as before 12-19;
/// up to 4,032, the largest multiple of 64 KiB of MB that fits the
/// setting), 0 leaves the setting as it is. A profile's value is raised,
/// never lowered.
fn heap_min() -> u32 {
    std::env::var("LARP_NV_SHADER_HEAP_MB")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .map_or(HEAP_DEFAULT, |mb| mb.min(4032) << 20)
}

/// The shader heap setting's value for a profile that has `before` (0 where
/// it has none): `before`, raised to `least` where it is less. The value is
/// a size in bytes: OR-ing a bit in (as before) made a user's 2 GiB
/// (0x80000000) 3 GiB (0xC0000000), a value no tool offers.
fn heap_value(before: u32, least: u32) -> u32 {
    before.max(least)
}

/// The shader disk cache's most size, in MB (`PS_SHADERDISKCACHE_MAX_SIZE_ID`),
/// and the driver's default for it (`PS_SHADERDISKCACHE_MAX_SIZE_DEFAULT`).
const SIZE_SETTING: u32 = 0x00AC_8497;

/// NVIDIA Smooth Motion's allowed graphics APIs for a profile (a bit mask; 0:
/// none). Not in NVAPI's header; writing it needs administrator rights, as
/// [`SETTING`] does. Being in ANY profile makes the driver load its Smooth
/// Motion layer (`NvPresent64.dll`, ~630 MB of the card at the first swap
/// chain, and a 4070 Ti tester's crash inside `Present` on 12-08); with this
/// at 0 it does not load (12-11 `larp swapprobe` under the test name
/// larp-test-sm4.exe: 40 MB after the swap chain against 645 MB, the 1 GiB
/// heap set in the same profile).
const SMOOTH_MOTION_APIS: u32 = 0xB0CC_0875;
const SIZE_DEFAULT_MB: u32 = 0x4000;

/// The size the profile's shader disk cache is raised to, in MB:
/// `LARP_NV_SHADER_CACHE_MB`, 102,400 (100 GB, the largest of NVIDIA's
/// settings program short of no limit) by default; 0 leaves it as it is.
/// The cache grows only as the driver compiles.
fn cache_target_mb() -> u32 {
    std::env::var("LARP_NV_SHADER_CACHE_MB").ok().and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(102_400)
}

/// `LARP_NV_GLOBAL_CACHE=1` (off by default): the same steps also raise the
/// driver's GLOBAL profile's shader disk cache size to [`cache_target_mb`]
/// (never lowering it). On the owner's RTX 5080 (driver 621.01, 12-20) the
/// program's profile held 102,400 MB while the global profile had no value
/// (the driver's 16 GiB default) and `DXCache` stood at 236 files, 19.87 GB,
/// through a whole new translation's compiles: it did not grow, so entries
/// were evicted and the driver compiled pipelines again in play (pipelines
/// made from our blobs 4-5x slower than with its cache warm, its background
/// compile threads running at every long frame). A change to every program's
/// driver settings: only with the player's consent.
fn global_cache_on() -> bool {
    std::env::var("LARP_NV_GLOBAL_CACHE").is_ok_and(|v| v.trim() == "1")
}

/// The profile a program with none is put into.
const PROFILE: &str = "larp";

/// The profile a program with none is put into: [`PROFILE`], or
/// `LARP_NV_PROFILE_NAME` for a measurement under a test file name (a
/// profile of its own, so that a shader heap below 1 GiB never reaches the
/// programs in [`PROFILE`]: the value in a profile is raised, never lowered).
fn profile_name() -> String {
    std::env::var("LARP_NV_PROFILE_NAME").ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()).unwrap_or_else(|| PROFILE.to_owned())
}

/// `NvAPI_Status` values with a meaning here.
const SETTING_NOT_FOUND: i32 = -160;
const PROFILE_NOT_FOUND: i32 = -163;
const EXECUTABLE_NOT_FOUND: i32 = -166;
const INVALID_USER_PRIVILEGE: i32 = -137;

/// `NvAPI_UnicodeString`.
type Text = [u16; 2048];

/// `NVDRS_PROFILE_V1`.
#[repr(C)]
struct Profile {
    version: u32,
    name: Text,
    gpu_support: u32,
    is_predefined: u32,
    applications: u32,
    settings: u32,
}

/// `NVDRS_APPLICATION_V1`.
#[repr(C)]
struct Application {
    version: u32,
    is_predefined: u32,
    name: Text,
    friendly_name: Text,
    launcher: Text,
}

/// A value of `NVDRS_SETTING_V1`: a union whose largest member is the
/// binary one (a length and 4096 bytes), packed to 4; a DWORD is its first
/// four bytes.
#[repr(C)]
struct Value {
    dword: u32,
    rest: [u8; 4096],
}

/// `NVDRS_SETTING_V1` (packed to 4, which these fields are without it).
#[repr(C)]
struct Setting {
    version: u32,
    name: Text,
    id: u32,
    /// `NVDRS_SETTING_TYPE`: 0 is a DWORD.
    kind: u32,
    location: u32,
    is_current_predefined: u32,
    is_predefined_valid: u32,
    predefined: Value,
    current: Value,
}

const _: () = assert!(
    size_of::<Profile>() == 4116 && size_of::<Application>() == 12296 && size_of::<Setting>() == 12320
);

type Handle = *mut c_void;

/// The functions, each with its signature from NVAPI's header.
struct Api {
    create_session: unsafe extern "C" fn(*mut Handle) -> i32,
    destroy_session: unsafe extern "C" fn(Handle) -> i32,
    load_settings: unsafe extern "C" fn(Handle) -> i32,
    save_settings: unsafe extern "C" fn(Handle) -> i32,
    create_profile: unsafe extern "C" fn(Handle, *mut Profile, *mut Handle) -> i32,
    find_profile_by_name: unsafe extern "C" fn(Handle, *mut u16, *mut Handle) -> i32,
    create_application: unsafe extern "C" fn(Handle, Handle, *mut Application) -> i32,
    find_application_by_name: unsafe extern "C" fn(Handle, *mut u16, *mut Handle, *mut Application) -> i32,
    set_setting: unsafe extern "C" fn(Handle, Handle, *mut Setting) -> i32,
    get_setting: unsafe extern "C" fn(Handle, Handle, u32, *mut Setting) -> i32,
    get_current_global_profile: unsafe extern "C" fn(Handle, *mut Handle) -> i32,
}

/// A session of the settings database, ended when dropped.
struct Session<'a> {
    api: &'a Api,
    handle: Handle,
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        // SAFETY: the session this made.
        unsafe { (self.api.destroy_session)(self.handle) };
    }
}

/// What [`write`] found or did.
pub struct Done {
    /// The program was in no profile and was put into [`PROFILE`].
    pub added: bool,
    /// The application entry of the profile that the program's path matched
    /// (the one the driver uses at launch).
    pub matched: String,
    /// The setting's value in the profile before, and now.
    pub before: u32,
    pub now: u32,
    /// The shader disk cache's size in MB ([`SIZE_SETTING`]) as the
    /// profile gave it before (and where NVAPI says that value is from:
    /// 0 the profile, 1 the global profile, 2 the base profile, 3 the
    /// driver's default), and now; the global profile's.
    pub size_before: Option<(u32, u32)>,
    pub size_now: u32,
    pub size_global: Option<u32>,
}

impl Done {
    /// Whether anything was written.
    fn wrote(&self) -> bool {
        self.added || self.before != self.now || self.size_before.map(|(v, _)| v) != Some(self.size_now)
    }

    /// The shader disk cache's sizes, as the lines say them.
    fn sizes(&self) -> String {
        let mb = |v: u32| if v == u32::MAX { "no limit".to_owned() } else { format!("{v} MB") };
        let before = match self.size_before {
            Some((v, 0)) => format!("{} in the profile", mb(v)),
            Some((v, at)) => format!("{} (from {})", mb(v), ["the profile", "the global profile", "the base profile", "the driver's default"].get(at as usize).unwrap_or(&"?")),
            None => format!("not set ({} by default)", mb(SIZE_DEFAULT_MB)),
        };
        let global = self.size_global.map_or_else(|| "not set".to_owned(), mb);
        format!("shader disk cache size before {before}, now {}; global profile {global}", mb(self.size_now))
    }
}

/// Why [`write`] did not finish: the step, and NVAPI's status where a call
/// refused (0 otherwise).
struct Refused {
    why: String,
    status: i32,
}

impl From<String> for Refused {
    fn from(why: String) -> Self {
        Self { why, status: 0 }
    }
}

impl From<&str> for Refused {
    fn from(why: &str) -> Self {
        why.to_owned().into()
    }
}

/// `text` as NVAPI takes a string; `None` if it does not fit.
fn text(text: &str) -> Option<Box<Text>> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut out: Box<Text> = Box::new([0; 2048]);
    // One unit at least stays the terminator.
    out.get_mut(..units.len()).filter(|_| units.len() < 2048)?.copy_from_slice(&units);
    Some(out)
}

/// The program's path as the driver's settings database keys an application:
/// a DOS (`C:\...`) or UNC (`\\server\...`) path with backslashes, never a
/// verbatim (`\\?\`) one. NVAPI promises the profile a process gets at
/// launch for such a path only; a program started through a verbatim or
/// forward-slashed path (a canonicalized path in a script) is otherwise
/// looked up by a key the driver may match to no profile, so the profile it
/// uses at launch goes unread and unset.
fn lookup_name(exe: &str) -> Result<String, String> {
    use std::path::{Component, Path, Prefix};

    let mut name = exe.replace('/', "\\");
    if name.starts_with(r"\\?\") && name.split('\\').any(|part| part.ends_with(['.', ' '])) {
        return Err("stripping the verbatim path prefix would change the program's name".to_owned());
    }
    let path = Path::new(&name);
    match path.components().next() {
        Some(Component::Prefix(p)) if path.is_absolute() => match p.kind() {
            Prefix::VerbatimDisk(_) => name.replace_range(..4, ""),
            Prefix::VerbatimUNC(_, _) => name.replace_range(..8, r"\\"),
            Prefix::Disk(_) | Prefix::UNC(_, _) => (),
            _ => return Err(format!("{exe}: not a DOS or UNC path")),
        },
        _ => return Err(format!("{exe}: not a full path")),
    }
    if name.contains('\0') {
        return Err(format!("{exe}: has a NUL"));
    }
    Ok(name)
}

/// An NVAPI string as text, up to its terminator.
fn untext(text: &Text) -> String {
    let end = text.iter().position(|&u| u == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}

/// A structure of NVAPI's, zeroed.
fn zeroed<T>() -> Box<T> {
    // SAFETY: called for the structures above, plain integers throughout.
    Box::new(unsafe { std::mem::zeroed() })
}

/// The functions; `Err` where NVAPI or its driver is not there.
fn load() -> Result<Api, String> {
    let query = crate::reflex::interface()?;
    let find = |id: u32, name: &str| {
        // SAFETY: NVAPI's one export, which takes a function's number and
        // returns the function or null.
        let f = unsafe { query(id) };
        if f.is_null() { Err(format!("NVAPI has no {name}")) } else { Ok(f) }
    };
    // SAFETY: each is NVAPI's function of that number, with its signature
    // from NVAPI's header.
    let api = unsafe {
        Api {
            create_session: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut Handle) -> i32>(find(
                CREATE_SESSION,
                "NvAPI_DRS_CreateSession",
            )?),
            destroy_session: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle) -> i32>(find(
                DESTROY_SESSION,
                "NvAPI_DRS_DestroySession",
            )?),
            load_settings: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle) -> i32>(find(
                LOAD_SETTINGS,
                "NvAPI_DRS_LoadSettings",
            )?),
            save_settings: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle) -> i32>(find(
                SAVE_SETTINGS,
                "NvAPI_DRS_SaveSettings",
            )?),
            create_profile: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(Handle, *mut Profile, *mut Handle) -> i32,
            >(find(CREATE_PROFILE, "NvAPI_DRS_CreateProfile")?),
            find_profile_by_name: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(Handle, *mut u16, *mut Handle) -> i32,
            >(find(FIND_PROFILE_BY_NAME, "NvAPI_DRS_FindProfileByName")?),
            create_application: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(Handle, Handle, *mut Application) -> i32,
            >(find(CREATE_APPLICATION, "NvAPI_DRS_CreateApplication")?),
            find_application_by_name: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(Handle, *mut u16, *mut Handle, *mut Application) -> i32,
            >(find(FIND_APPLICATION_BY_NAME, "NvAPI_DRS_FindApplicationByName")?),
            set_setting: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle, Handle, *mut Setting) -> i32>(
                find(SET_SETTING, "NvAPI_DRS_SetSetting")?,
            ),
            get_setting: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(Handle, Handle, u32, *mut Setting) -> i32,
            >(find(GET_SETTING, "NvAPI_DRS_GetSetting")?),
            get_current_global_profile: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle, *mut Handle) -> i32>(
                find(GET_CURRENT_GLOBAL_PROFILE, "NvAPI_DRS_GetCurrentGlobalProfile")?,
            ),
        }
    };
    Ok(api)
}

/// `Ok` for status 0, else the call and its status.
fn ok(status: i32, call: &str) -> Result<(), Refused> {
    if status == 0 { Ok(()) } else { Err(Refused { why: format!("{call}: status {status}"), status }) }
}

/// Has the shader heap setting at its least ([`heap_min`]) in this program's profile (the module's
/// comment), through `api`.
fn write(api: &Api) -> Result<Done, Refused> {
    let path = std::env::current_exe().map_err(|e| format!("the program's path: {e}"))?;
    let file = path.file_name().and_then(|n| n.to_str()).ok_or("the program's file name is not text")?;
    let key = lookup_name(path.to_str().ok_or("the program's path is not text")?)?;
    let mut full = text(&key).ok_or("the program's path does not fit an NVAPI string")?;
    let name = text(file).ok_or("the program's file name does not fit an NVAPI string")?;

    let mut handle: Handle = std::ptr::null_mut();
    // SAFETY: an out pointer for the session's handle.
    ok(unsafe { (api.create_session)(&mut handle) }, "NvAPI_DRS_CreateSession")?;
    let session = Session { api, handle };
    // SAFETY: the session.
    ok(unsafe { (api.load_settings)(session.handle) }, "NvAPI_DRS_LoadSettings")?;
    // The global profile's cache size, read first: said with any refusal
    // below, which comes before this program's profile can be read when the
    // program is not in one yet.
    let global_size = |at: Handle| -> Option<u32> {
        let mut setting = zeroed::<Setting>();
        setting.version = crate::reflex::version::<Setting>();
        // SAFETY: the session, a profile and an out structure.
        let status = unsafe { (api.get_setting)(session.handle, at, SIZE_SETTING, &mut *setting) };
        (status == 0 && setting.kind == 0).then(|| setting.current.dword)
    };
    let mut global: Handle = std::ptr::null_mut();
    // SAFETY: the session and an out pointer.
    let size_global =
        if unsafe { (api.get_current_global_profile)(session.handle, &mut global) } == 0 { global_size(global) } else { None };
    let note = |mut r: Refused| {
        r.why = format!(
            "{} (the global profile's shader disk cache size: {}; the driver's default is {SIZE_DEFAULT_MB} MB)",
            r.why,
            size_global.map_or_else(|| "not set".to_owned(), |v| format!("{v} MB"))
        );
        r
    };

    // The profile the driver has for this program, else ours with the
    // program put into it.
    let mut profile: Handle = std::ptr::null_mut();
    let mut application = zeroed::<Application>();
    application.version = crate::reflex::version::<Application>();
    // SAFETY: the session, a terminated string of NVAPI's length, and out
    // pointers for the profile and the application's record.
    let found =
        unsafe { (api.find_application_by_name)(session.handle, full.as_mut_ptr(), &mut profile, &mut *application) };
    let added = found == EXECUTABLE_NOT_FOUND;
    if added {
        let mut ours = text(&profile_name()).ok_or("the profile's name does not fit an NVAPI string")?;
        // SAFETY: the session, a terminated string and an out pointer.
        let status = unsafe { (api.find_profile_by_name)(session.handle, ours.as_mut_ptr(), &mut profile) };
        if status == PROFILE_NOT_FOUND {
            let mut made = zeroed::<Profile>();
            made.version = crate::reflex::version::<Profile>();
            made.name = *ours;
            // SAFETY: the session, the profile's description and an out pointer.
            ok(unsafe { (api.create_profile)(session.handle, &mut *made, &mut profile) }, "NvAPI_DRS_CreateProfile")
                .map_err(note)?;
        } else {
            ok(status, "NvAPI_DRS_FindProfileByName")?;
        }
        let mut application = zeroed::<Application>();
        application.version = crate::reflex::version::<Application>();
        application.name = *name;
        // SAFETY: the session, the profile and the application's record.
        ok(
            unsafe { (api.create_application)(session.handle, profile, &mut *application) },
            "NvAPI_DRS_CreateApplication",
        )
        .map_err(note)?;
    } else {
        ok(found, "NvAPI_DRS_FindApplicationByName")?;
    }
    // The application entry the driver matched for the path: the file name,
    // or a path of its own (a user's in Profile Inspector), said in the lines.
    let matched = if added { file.to_owned() } else { untext(&application.name) };

    let mut setting = zeroed::<Setting>();
    setting.version = crate::reflex::version::<Setting>();
    // SAFETY: the session, the profile and an out structure.
    let status = unsafe { (api.get_setting)(session.handle, profile, SETTING, &mut *setting) };
    let before = match status {
        0 if setting.kind == 0 => setting.current.dword,
        0 => return Err(format!("the setting is of type {}, not a DWORD", setting.kind).into()),
        SETTING_NOT_FOUND => 0,
        _ => return Err(Refused { why: format!("NvAPI_DRS_GetSetting: status {status}"), status }),
    };
    let now = heap_value(before, heap_min());
    let set = |id: u32, value: u32| {
        let mut setting = zeroed::<Setting>();
        setting.version = crate::reflex::version::<Setting>();
        setting.id = id;
        setting.current.dword = value;
        // SAFETY: the session, the profile and the setting.
        ok(unsafe { (api.set_setting)(session.handle, profile, &mut *setting) }, "NvAPI_DRS_SetSetting")
    };
    if now != before {
        set(SETTING, now).map_err(note)?;
    }

    // NVIDIA Smooth Motion off for this program ([`SMOOTH_MOTION_APIS`] 0):
    // without it, being in a profile loads the Smooth Motion layer.
    let mut motion = zeroed::<Setting>();
    motion.version = crate::reflex::version::<Setting>();
    // SAFETY: the session, the profile and an out structure.
    let motion_before = match unsafe { (api.get_setting)(session.handle, profile, SMOOTH_MOTION_APIS, &mut *motion) } {
        0 if motion.kind == 0 => Some(motion.current.dword),
        _ => None,
    };
    let motion_set = motion_before != Some(0);
    if motion_set {
        match set(SMOOTH_MOTION_APIS, 0) {
            Ok(()) => {}
            // Like the heap, it needs administrator rights: the launcher's
            // one-time step is asked for.
            Err(r) if r.status == INVALID_USER_PRIVILEGE => return Err(note(r)),
            // A driver without the setting: the heap is still written.
            Err(r) => tracing::warn!(why = %r.why, "NVIDIA driver profile: Smooth Motion could not be turned off for this program"),
        }
    }

    // The shader disk cache's size: raised, never lowered ([`SIZE_SETTING`]).
    let read = |at: Handle| -> Result<Option<(u32, u32)>, Refused> {
        let mut setting = zeroed::<Setting>();
        setting.version = crate::reflex::version::<Setting>();
        // SAFETY: the session, a profile and an out structure.
        match unsafe { (api.get_setting)(session.handle, at, SIZE_SETTING, &mut *setting) } {
            0 if setting.kind == 0 => Ok(Some((setting.current.dword, setting.location))),
            0 => Err(format!("the cache size setting is of type {}, not a DWORD", setting.kind).into()),
            SETTING_NOT_FOUND => Ok(None),
            status => Err(Refused { why: format!("NvAPI_DRS_GetSetting (cache size): status {status}"), status }),
        }
    };
    let size_before = read(profile)?;
    let effective = size_before.map_or(size_global.unwrap_or(SIZE_DEFAULT_MB), |(v, _)| v);
    let target = cache_target_mb();
    let size_now = if target != 0 && effective < target { target } else { effective };
    let raised = size_now != effective;
    if raised {
        set(SIZE_SETTING, size_now).map_err(|mut r| {
            r.why = format!(
                "{} (raising the shader disk cache's size from {effective} MB to {size_now} MB; the profile has {:?}, the global profile {size_global:?})",
                r.why, size_before
            );
            r
        })?;
    }
    // The global profile's cache size too, with `LARP_NV_GLOBAL_CACHE=1`
    // ([`global_cache_on`]): raised, never lowered; a refusal is said and
    // changes nothing else.
    let mut global_raised = false;
    if global_cache_on() && target != 0 && !global.is_null() && size_global.unwrap_or(SIZE_DEFAULT_MB) < target {
        let mut setting = zeroed::<Setting>();
        setting.version = crate::reflex::version::<Setting>();
        setting.id = SIZE_SETTING;
        setting.current.dword = target;
        // SAFETY: the session, the global profile and the setting.
        match ok(unsafe { (api.set_setting)(session.handle, global, &mut *setting) }, "NvAPI_DRS_SetSetting (global cache size)") {
            Ok(()) => {
                global_raised = true;
                tracing::info!(before = ?size_global, now = target, "NVIDIA driver profile: the global profile's shader disk cache size raised (LARP_NV_GLOBAL_CACHE)");
            }
            // Without administrator rights: said as the heap's refusal is (exit 2,
            // the launcher's administrator prompt), nothing saved.
            Err(r) if r.status == INVALID_USER_PRIVILEGE => return Err(note(r)),
            Err(r) => tracing::warn!(why = %r.why, "NVIDIA driver profile: the global profile's shader disk cache size could not be raised (LARP_NV_GLOBAL_CACHE)"),
        }
    }
    if added || now != before || raised || motion_set || global_raised {
        // SAFETY: the session.
        ok(unsafe { (api.save_settings)(session.handle) }, "NvAPI_DRS_SaveSettings")?;
    }
    // Unraised, the value it had (from the global profile or the default
    // where the profile has none), so that nothing counts as written.
    let size_before =
        if raised { size_before } else { Some(size_before.unwrap_or((effective, if size_global.is_some() { 1 } else { 3 }))) };
    Ok(Done { added, matched, before, now, size_before, size_now, size_global })
}

/// What [`ensure`] found or did.
pub enum Outcome {
    /// No NVAPI driver settings here (Wine, another card's driver): why.
    NotHere(String),
    /// The setting was at its least already, the cache's size as large: the
    /// values.
    Set(Done),
    /// The setting or the cache's size was written.
    Written(Done),
    /// A step failed: why, and whether it was refused for want of
    /// administrator rights.
    Refused { why: String, needs_administrator: bool },
}

/// Has the shader heap setting in this program's profile (the module's comment), saying
/// what was found or done.
pub fn ensure() -> Outcome {
    if crate::host::on_wine() {
        return Outcome::NotHere("under Wine, whose driver has no settings database".to_owned());
    }
    let api = match load() {
        Ok(api) => api,
        Err(why) => return Outcome::NotHere(why),
    };
    match write(&api) {
        Ok(done) if !done.wrote() => Outcome::Set(done),
        Ok(done) => Outcome::Written(done),
        Err(Refused { why, status }) => Outcome::Refused { why, needs_administrator: status == INVALID_USER_PRIVILEGE },
    }
}

/// `LARP_NV_PROFILE=1`: the driver's settings database is read and written
/// as before 2026-12-10 (the shader heap and the shader disk cache's size in
/// this program's profile, the program put into [`PROFILE`] when it is in
/// none), at the start ([`apply`]) and by the launcher's `nvprofile` step,
/// which then also starts the game as the package's own program. Anything
/// else, and unset (the default on every card): neither read nor written,
/// so a program under a file name no profile has runs with the driver's
/// defaults and without the Smooth Motion layer (the module's comment).
pub fn wanted() -> bool {
    on(std::env::var("LARP_NV_PROFILE").ok().as_deref())
}

/// [`wanted`] for the switch's value (`None` unset).
pub fn on(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Before the host device is made: the setting is in this program's driver
/// profile from here on (the module's comment). What was found or done is
/// said in one line; a failure leaves the steps to the user.
pub(crate) fn apply() {
    if !wanted() {
        let _ = HEAP_BYTES.set(Some(DRIVER_DEFAULT_HEAP));
        let _ = HEAP_STATE.set(
            "the driver's default, 512 MiB, unless this file name's profile has more (not looked at: LARP_NV_PROFILE \
             is not 1)"
                .to_owned(),
        );
        tracing::info!(
            "NVIDIA driver profile: not looked at and nothing written (the default; LARP_NV_PROFILE=1 writes the \
             shader heap setting): the driver applies whatever profile it already has for this program's file name \
             (none for a new name: its defaults, no Smooth Motion layer)"
        );
        return;
    }
    let setting = format_args!("{SETTING:#010x}");
    let outcome = ensure();
    let mib = |v: u32| if v == 0 { "the driver's default, 512 MiB".to_owned() } else { format!("{} MiB", v >> 20) };
    let _ = HEAP_BYTES.set(heap_bytes_of(&outcome));
    let _ = HEAP_STATE.set(match &outcome {
        Outcome::NotHere(_) => "no NVIDIA driver settings here".to_owned(),
        Outcome::Set(done) => format!("{} (this program's profile)", mib(done.now)),
        Outcome::Written(done) => {
            format!("{} written at this start (was {}; the driver may still use the old value until the next start)", mib(done.now), mib(done.before))
        }
        Outcome::Refused { needs_administrator, .. } => format!(
            "the driver's default, 512 MiB, unless set by hand (not written{})",
            if *needs_administrator { ": needs administrator rights" } else { "" }
        ),
    });
    match outcome {
        Outcome::NotHere(why) => tracing::debug!(why, "NVIDIA driver profile: nothing set, no NVAPI driver settings here"),
        Outcome::Set(done) => {
            tracing::info!(
                %setting,
                value = format_args!("{:#010x}", done.now),
                cache = %done.sizes(),
                matched = %done.matched,
                "NVIDIA driver profile: the shader heap setting is set, the shader disk cache's size is as large"
            );
        }
        Outcome::Written(done) => tracing::info!(
            %setting,
            before = format_args!("{:#010x}", done.before),
            now = format_args!("{:#010x}", done.now),
            cache = %done.sizes(),
            matched = %done.matched,
            program_added_to_profile = done.added.then(profile_name),
            "NVIDIA driver profile: the shader heap setting and the shader disk cache's size were written for this \
             program; the driver may have read the profile before this, the next start has them for certain"
        ),
        Outcome::Refused { why, needs_administrator: true } => tracing::warn!(
            %setting,
            at_least = format_args!("{:#010x}", heap_min()),
            why,
            "NVIDIA driver profile: the shader heap setting or the shader disk cache's size is not set, and \
             writing them needs administrator rights: run `larp nvprofile` as administrator once (the package's \
             configure.cmd does, with one prompt), or set them by hand in this program's profile (NVIDIA Profile \
             Inspector)"
        ),
        Outcome::Refused { why, needs_administrator: false } => tracing::warn!(
            %setting,
            at_least = format_args!("{:#010x}", heap_min()),
            why,
            "NVIDIA driver profile: the shader heap setting could not be written; set it by hand in this program's \
             profile (NVIDIA Profile Inspector)"
        ),
    }
}

/// What the start found of the shader heap setting ([`apply`]), for the
/// pipeline lines and the removal's.
static HEAP_STATE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// "shader heap: ..." as [`apply`] found it; "not looked at yet" before.
pub(crate) fn heap_state() -> String {
    format!("shader heap: {}", HEAP_STATE.get().map_or("not looked at yet", String::as_str))
}

/// The driver's shader heap when no profile sets it: 512 MiB for D3D12
/// (the module's comment).
const DRIVER_DEFAULT_HEAP: u64 = 512 << 20;

/// The shader heap this process can count on, in bytes, as [`apply`] found
/// it ([`heap_bytes_of`]); [`DRIVER_DEFAULT_HEAP`] when the profile was not
/// looked at (`LARP_NV_PROFILE` not 1: a profile set by hand may have more,
/// which is not known). For the cap on the live host pipelines
/// (`LARP_PIPELINE_HEAP_CAP`, `crate::pipeline` `make::heapcap`).
static HEAP_BYTES: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();

/// The shader heap in bytes as [`apply`] found it ([`HEAP_BYTES`]): `None`
/// before [`apply`] and where there are no NVIDIA driver settings.
pub(crate) fn heap_bytes() -> Option<u64> {
    HEAP_BYTES.get().copied().flatten()
}

/// The heap a start with `outcome` runs with, at the least: the profile's
/// value where it was set already; the value BEFORE a write (the driver may
/// have read the profile before it, the module's comment), the driver's
/// 512 MiB where that was 0; the driver's 512 MiB where nothing could be
/// written (unless set by hand, which is not known); none without NVIDIA's
/// driver settings.
fn heap_bytes_of(outcome: &Outcome) -> Option<u64> {
    let bytes = |v: u32| if v == 0 { DRIVER_DEFAULT_HEAP } else { u64::from(v) };
    match outcome {
        Outcome::NotHere(_) => None,
        Outcome::Set(done) => Some(bytes(done.now)),
        Outcome::Written(done) => Some(bytes(done.before)),
        Outcome::Refused { .. } => Some(DRIVER_DEFAULT_HEAP),
    }
}

/// The driver's own settings for DLSS frame generation (NVAPI's
/// `NvApiDriverSettings.h`; in the NVIDIA app "DLSS Override - Frame
/// Generation", per program or for all): "Enable DLSS-FG override",
/// "Override DLSSG mode" (0 none, 1 off, 2 on, 3 auto, 4 dynamic), "Override
/// DLSSG multi-frame count" (0 none, else the frames generated to each of
/// the program's), "Override maximum DLSSG dynamic multi frame count" and
/// "Override DLSSG Target Frame Rate".
const FG_OVERRIDE: u32 = 0x10E4_1E03;
const FG_MODE: u32 = 0x1030_8298;
const FG_COUNT: u32 = 0x104D_6667;
const FG_DYNAMIC_MOST: u32 = 0x1056_2D0F;
const FG_DYNAMIC_TARGET: u32 = 0x10CF_4125;

/// What the driver's settings make of DLSS frame generation for this
/// program, whatever the program asks Streamline for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FrameGenerationOverride {
    /// "Enable DLSS-FG override".
    pub enabled: bool,
    /// "Override DLSSG mode": 0 none.
    pub mode: u32,
    /// The frames generated to each of the program's: 0 none set.
    pub count: u32,
    pub dynamic_most: u32,
    pub dynamic_target: u32,
    /// Where the count is from: 0 this program's profile, 1 the global
    /// profile, 2 the base profile, 3 the driver's default.
    pub count_from: u32,
}

impl FrameGenerationOverride {
    /// Whether the driver sets anything of its own.
    pub(crate) fn any(&self) -> bool {
        self.enabled || self.mode != 0 || self.count != 0 || self.dynamic_most != 0 || self.dynamic_target != 0
    }

    /// As the log and the menu say it.
    pub(crate) fn said(&self) -> String {
        let mode = ["not set", "off", "on", "auto", "dynamic"].get(self.mode as usize).copied().unwrap_or("?");
        let from = ["this program's driver profile", "the driver's global profile", "the driver's base profile", "the driver's default"]
            .get(self.count_from as usize)
            .copied()
            .unwrap_or("?");
        let count = match self.count {
            0 => "no count".to_owned(),
            n => format!("{n} generated to each frame ({}x), from {from}", n + 1),
        };
        format!(
            "DLSS-FG override {}, mode {mode}, {count}, dynamic most {}, dynamic target {}",
            if self.enabled { "on" } else { "off" },
            self.dynamic_most,
            self.dynamic_target
        )
    }
}

/// The driver's settings for DLSS frame generation as it gives them to this
/// program (its profile's, else the global profile's), read once and only
/// read; `None` where there is no settings database, a step failed or
/// `LARP_NV_FG_OVERRIDE=0`. A user's play of build 48 (12-15): the layer
/// asked Streamline for one frame to each of the title's, Streamline said
/// its most was 2 and showed 3 to each, with "Override DLSSG multi-frame
/// count" 2 in the driver's global profile.
pub(crate) fn frame_generation_override() -> Option<FrameGenerationOverride> {
    static READ: std::sync::OnceLock<Option<FrameGenerationOverride>> = std::sync::OnceLock::new();
    *READ.get_or_init(|| {
        if crate::host::on_wine() || std::env::var("LARP_NV_FG_OVERRIDE").is_ok_and(|v| v.trim() == "0") {
            return None;
        }
        match read_frame_generation_override() {
            Ok(found) => Some(found),
            Err(r) => {
                tracing::debug!(why = r.why, status = r.status, "NVIDIA driver profile: its DLSS frame generation settings were not read");
                None
            }
        }
    })
}

fn read_frame_generation_override() -> Result<FrameGenerationOverride, Refused> {
    let api = load()?;
    let path = std::env::current_exe().map_err(|e| format!("the program's path: {e}"))?;
    let key = lookup_name(path.to_str().ok_or("the program's path is not text")?)?;
    let mut full = text(&key).ok_or("the program's path does not fit an NVAPI string")?;
    let mut handle: Handle = std::ptr::null_mut();
    // SAFETY: an out pointer for the session's handle.
    ok(unsafe { (api.create_session)(&mut handle) }, "NvAPI_DRS_CreateSession")?;
    let session = Session { api: &api, handle };
    // SAFETY: the session.
    ok(unsafe { (api.load_settings)(session.handle) }, "NvAPI_DRS_LoadSettings")?;
    let mut global: Handle = std::ptr::null_mut();
    // SAFETY: the session and an out pointer.
    ok(unsafe { (api.get_current_global_profile)(session.handle, &mut global) }, "NvAPI_DRS_GetCurrentGlobalProfile")?;
    let mut profile: Handle = std::ptr::null_mut();
    let mut application = zeroed::<Application>();
    application.version = crate::reflex::version::<Application>();
    // SAFETY: the session, a terminated string and out pointers.
    let found =
        unsafe { (api.find_application_by_name)(session.handle, full.as_mut_ptr(), &mut profile, &mut *application) };
    // A program in no profile gets the global profile's values.
    let (at, in_profile) = if found == 0 { (profile, true) } else { (global, false) };
    let read = |id: u32| {
        let mut setting = zeroed::<Setting>();
        setting.version = crate::reflex::version::<Setting>();
        // SAFETY: the session, a profile and an out structure.
        let status = unsafe { (api.get_setting)(session.handle, at, id, &mut *setting) };
        // Not set anywhere, or not a setting of this driver: none.
        (status == 0).then(|| (setting.current.dword, if in_profile { setting.location } else { 1 }))
    };
    let value = |id: u32| read(id).map_or(0, |(v, _)| v);
    let (count, count_from) = read(FG_COUNT).unwrap_or((0, 3));
    Ok(FrameGenerationOverride {
        enabled: value(FG_OVERRIDE) != 0,
        mode: value(FG_MODE),
        count,
        dynamic_most: value(FG_DYNAMIC_MOST),
        dynamic_target: value(FG_DYNAMIC_TARGET),
        count_from,
    })
}

/// `LARP_NV_READ=<id>,<id>,...` (hex): the settings' values as the driver
/// gives them to this program (its profile's, else the global profile's),
/// with where each value is from; nothing is written. One line per setting.
fn read_only(ids: &str) -> Result<Vec<String>, Refused> {
    let api = load()?;
    let path = std::env::current_exe().map_err(|e| format!("the program's path: {e}"))?;
    let key = lookup_name(path.to_str().ok_or("the program's path is not text")?)?;
    let mut full = text(&key).ok_or("the program's path does not fit an NVAPI string")?;
    let mut handle: Handle = std::ptr::null_mut();
    // SAFETY: an out pointer for the session's handle.
    ok(unsafe { (api.create_session)(&mut handle) }, "NvAPI_DRS_CreateSession")?;
    let session = Session { api: &api, handle };
    // SAFETY: the session.
    ok(unsafe { (api.load_settings)(session.handle) }, "NvAPI_DRS_LoadSettings")?;
    let mut global: Handle = std::ptr::null_mut();
    // SAFETY: the session and an out pointer.
    ok(unsafe { (api.get_current_global_profile)(session.handle, &mut global) }, "NvAPI_DRS_GetCurrentGlobalProfile")?;
    let mut profile: Handle = std::ptr::null_mut();
    let mut application = zeroed::<Application>();
    application.version = crate::reflex::version::<Application>();
    // SAFETY: the session, a terminated string and out pointers.
    let found =
        unsafe { (api.find_application_by_name)(session.handle, full.as_mut_ptr(), &mut profile, &mut *application) };
    let mut lines = vec![if found == 0 {
        format!("this program is in a profile (application \"{}\")", untext(&application.name))
    } else {
        format!(
            "this program is in no profile (status {found}){}",
            if ids.trim().is_empty() { "" } else { "; the global profile's values" }
        )
    }];
    let at = if found == 0 { profile } else { global };
    for id in ids.split(',').map(str::trim).filter(|v| !v.is_empty()) {
        let Ok(id) = u32::from_str_radix(id.trim_start_matches("0x").trim_start_matches("0X"), 16) else {
            lines.push(format!("{id}: not a hex number"));
            continue;
        };
        for (name, from) in [("this program's", at), ("global", global)] {
            let mut setting = zeroed::<Setting>();
            setting.version = crate::reflex::version::<Setting>();
            // SAFETY: the session, a profile and an out structure.
            let status = unsafe { (api.get_setting)(session.handle, from, id, &mut *setting) };
            lines.push(match status {
                0 => format!(
                    "{id:#010x} ({name}): \"{}\" type {} value {:#010x} from {} (predefined {:#010x}, valid {})",
                    untext(&setting.name),
                    setting.kind,
                    setting.current.dword,
                    ["this profile", "the global profile", "the base profile", "the driver's default"]
                        .get(setting.location as usize)
                        .unwrap_or(&"?"),
                    setting.predefined.dword,
                    setting.is_predefined_valid
                ),
                SETTING_NOT_FOUND => format!("{id:#010x} ({name}): not set anywhere"),
                st => format!("{id:#010x} ({name}): status {st}"),
            });
        }
    }
    Ok(lines)
}

/// `LARP_NV_SET=<id>=<value>,...` (hex), for measurements under test names
/// only: refused unless the program's file name starts with `larp-av-` and
/// `LARP_NV_PROFILE_NAME` starts with `larp-test-`. The program is put into
/// that profile if it is in none (a program already in one keeps it), the
/// DWORD settings are written there and the database saved.
fn set_only(spec: &str) -> Result<Vec<String>, Refused> {
    let path = std::env::current_exe().map_err(|e| format!("the program's path: {e}"))?;
    let file = path.file_name().and_then(|n| n.to_str()).ok_or("the program's file name is not text")?.to_owned();
    let profile_name = profile_name();
    if !file.to_ascii_lowercase().starts_with("larp-av-") || !profile_name.starts_with("larp-test-") {
        return Err(format!("refused: {file} / profile {profile_name}: only a larp-av-* test program into a larp-test-* profile").into());
    }
    let mut values = Vec::new();
    for pair in spec.split(',').map(str::trim).filter(|v| !v.is_empty()) {
        let hex = |v: &str| u32::from_str_radix(v.trim().trim_start_matches("0x").trim_start_matches("0X"), 16).ok();
        let (id, value) = pair.split_once('=').ok_or_else(|| format!("{pair}: not <id>=<value>"))?;
        values.push((hex(id).ok_or_else(|| format!("{id}: not hex"))?, hex(value).ok_or_else(|| format!("{value}: not hex"))?));
    }
    let api = load()?;
    let key = lookup_name(path.to_str().ok_or("the program's path is not text")?)?;
    let mut full = text(&key).ok_or("the program's path does not fit an NVAPI string")?;
    let mut handle: Handle = std::ptr::null_mut();
    // SAFETY: an out pointer for the session's handle.
    ok(unsafe { (api.create_session)(&mut handle) }, "NvAPI_DRS_CreateSession")?;
    let session = Session { api: &api, handle };
    // SAFETY: the session.
    ok(unsafe { (api.load_settings)(session.handle) }, "NvAPI_DRS_LoadSettings")?;
    let mut profile: Handle = std::ptr::null_mut();
    let mut application = zeroed::<Application>();
    application.version = crate::reflex::version::<Application>();
    // SAFETY: the session, a terminated string and out pointers.
    let found =
        unsafe { (api.find_application_by_name)(session.handle, full.as_mut_ptr(), &mut profile, &mut *application) };
    let mut lines = Vec::new();
    if found == EXECUTABLE_NOT_FOUND {
        let mut ours = text(&profile_name).ok_or("the profile's name does not fit an NVAPI string")?;
        // SAFETY: the session, a terminated string and an out pointer.
        let status = unsafe { (api.find_profile_by_name)(session.handle, ours.as_mut_ptr(), &mut profile) };
        if status == PROFILE_NOT_FOUND {
            let mut made = zeroed::<Profile>();
            made.version = crate::reflex::version::<Profile>();
            made.name = *ours;
            // SAFETY: the session, the profile's description and an out pointer.
            ok(unsafe { (api.create_profile)(session.handle, &mut *made, &mut profile) }, "NvAPI_DRS_CreateProfile")?;
        } else {
            ok(status, "NvAPI_DRS_FindProfileByName")?;
        }
        let mut application = zeroed::<Application>();
        application.version = crate::reflex::version::<Application>();
        application.name = *text(&file).ok_or("the program's file name does not fit an NVAPI string")?;
        // SAFETY: the session, the profile and the application's record.
        ok(unsafe { (api.create_application)(session.handle, profile, &mut *application) }, "NvAPI_DRS_CreateApplication")?;
        lines.push(format!("{file} added to profile \"{profile_name}\""));
    } else {
        ok(found, "NvAPI_DRS_FindApplicationByName")?;
        lines.push(format!("{file} is in a profile already (application \"{}\")", untext(&application.name)));
    }
    for (id, value) in values {
        let mut setting = zeroed::<Setting>();
        setting.version = crate::reflex::version::<Setting>();
        setting.id = id;
        setting.current.dword = value;
        // SAFETY: the session, the profile and the setting.
        ok(unsafe { (api.set_setting)(session.handle, profile, &mut *setting) }, "NvAPI_DRS_SetSetting")?;
        lines.push(format!("{id:#010x} = {value:#010x} set"));
    }
    // SAFETY: the session.
    ok(unsafe { (api.save_settings)(session.handle) }, "NvAPI_DRS_SaveSettings")?;
    lines.push("saved".to_owned());
    Ok(lines)
}

/// `larp nvprofile`: with `write` (`--write`) or [`wanted`], [`ensure`], said
/// in one line on standard output. The exit code: 0 the setting is set (now
/// or before), 1 a step failed, 2 the write needs administrator rights, 3
/// nothing to do here (no NVIDIA driver settings). Without either, only
/// which profile this program's path is in (nothing written): 0 read, 1 a
/// step failed, 3 nothing to read here. The launcher asks the program the
/// game runs as that, for its log.
pub fn command(write: bool) -> i32 {
    if let Ok(spec) = std::env::var("LARP_NV_SET") {
        return match set_only(&spec) {
            Ok(lines) => {
                for line in lines {
                    println!("NVIDIA driver profile (test set): {line}");
                }
                0
            }
            Err(r) => {
                println!("NVIDIA driver profile (test set): {} (status {})", r.why, r.status);
                if r.status == INVALID_USER_PRIVILEGE { 2 } else { 1 }
            }
        };
    }
    if let Ok(ids) = std::env::var("LARP_NV_READ") {
        return match read_only(&ids) {
            Ok(lines) => {
                for line in lines {
                    println!("NVIDIA driver profile (read only): {line}");
                }
                0
            }
            Err(r) => {
                println!("NVIDIA driver profile (read only): {}", r.why);
                1
            }
        };
    }
    if !write && !wanted() {
        if crate::host::on_wine() {
            println!("NVIDIA driver profile: nothing to read here (under Wine, whose driver has no settings database)");
            return 3;
        }
        if let Err(why) = load() {
            println!("NVIDIA driver profile: nothing to read here ({why})");
            return 3;
        }
        return match read_only("") {
            Ok(lines) => {
                println!(
                    "NVIDIA driver profile (nothing written; --write or LARP_NV_PROFILE=1 writes): {}",
                    lines.join("; ")
                );
                0
            }
            Err(r) => {
                println!("NVIDIA driver profile (nothing written): {}", r.why);
                1
            }
        };
    }
    let path = std::env::current_exe().map_or_else(|_| "this program".to_owned(), |p| p.display().to_string());
    match ensure() {
        Outcome::NotHere(why) => {
            println!("NVIDIA driver profile: nothing to set here ({why})");
            3
        }
        Outcome::Set(done) => {
            println!(
                "NVIDIA driver profile: the shader heap setting is set for {path} (matched application \"{}\"; \
                 {SETTING:#010x} = {:#010x}); {}",
                done.matched,
                done.now,
                done.sizes()
            );
            0
        }
        Outcome::Written(done) => {
            let profile =
                if done.added { format!(" in profile \"{}\", the program added to it", profile_name()) } else { String::new() };
            println!(
                "NVIDIA driver profile: written for {path}{profile} (matched application \"{}\"): the shader \
                 heap setting ({SETTING:#010x}: {:#010x} -> {:#010x}); {}",
                done.matched,
                done.before,
                done.now,
                done.sizes()
            );
            0
        }
        Outcome::Refused { why, needs_administrator } => {
            if needs_administrator {
                println!("NVIDIA driver profile: writing the shader heap setting needs administrator rights ({why})");
                2
            } else {
                println!("NVIDIA driver profile: the shader heap setting could not be written ({why})");
                1
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The heap the cap on live host pipelines goes by: what the profile has,
    /// the value before a write (the driver may have read the old one), the
    /// driver's 512 MiB where nothing could be written, none off NVIDIA.
    #[test]
    fn the_heap_counted_on_is_the_least_the_driver_may_use() {
        let done = |before: u32, now: u32| Done {
            added: false,
            matched: String::new(),
            before,
            now,
            size_before: None,
            size_now: 0,
            size_global: None,
        };
        assert_eq!(heap_bytes_of(&Outcome::NotHere(String::new())), None);
        assert_eq!(heap_bytes_of(&Outcome::Set(done(0x8000_0000, 0x8000_0000))), Some(2 << 30));
        assert_eq!(heap_bytes_of(&Outcome::Set(done(0, 0))), Some(512 << 20), "0: the driver's default");
        assert_eq!(heap_bytes_of(&Outcome::Written(done(0x4000_0000, 0x8000_0000))), Some(1 << 30), "the old value");
        assert_eq!(heap_bytes_of(&Outcome::Written(done(0, 0x8000_0000))), Some(512 << 20));
        let refused = Outcome::Refused { why: String::new(), needs_administrator: true };
        assert_eq!(heap_bytes_of(&refused), Some(512 << 20));
    }

    /// The shader heap setting is a size: raised to the least where it is
    /// less, never OR-ed into, and a larger one is kept.
    #[test]
    fn the_shader_heap_is_raised_to_a_size_not_or_ed() {
        assert_eq!(heap_value(0, HEAP_MIN), 0x4000_0000, "not set: 1 GiB");
        assert_eq!(heap_value(0x2000_0000, HEAP_MIN), 0x4000_0000, "512 MB: 1 GiB");
        assert_eq!(heap_value(0x4000_0000, HEAP_MIN), 0x4000_0000);
        assert_eq!(heap_value(0x8000_0000, HEAP_MIN), 0x8000_0000, "a user's 2 GiB stays 2 GiB, not 3");
        assert_eq!(heap_value(0x8000_0000, 0), 0x8000_0000);
        assert_eq!(heap_value(0x1000_0000, 0), 0x1000_0000, "0: left as it is");
        assert_eq!(HEAP_MIN % 0x1_0000, 0, "a multiple of 64 KiB");
        assert_eq!(heap_value(0x4000_0000, HEAP_DEFAULT), 0x8000_0000, "the 1 GiB of builds 34-60: 2 GiB");
        assert_eq!(heap_value(0xC000_0000, HEAP_DEFAULT), 0xC000_0000, "more is kept");
        assert_eq!(HEAP_DEFAULT % 0x1_0000, 0, "a multiple of 64 KiB");
        assert_eq!(4032u32 << 20, 0xFC00_0000);
    }

    /// The driver is asked by a DOS or UNC path with backslashes: a verbatim
    /// or forward-slashed path of the program is turned into one, and what
    /// cannot be one is refused rather than looked up by a key no profile has.
    #[test]
    fn the_driver_is_asked_by_a_dos_or_unc_path() {
        for (input, expected) in [
            (r"C:\Games\mangrove.exe", r"C:\Games\mangrove.exe"),
            (r"\\?\C:\Games ü\mangrove.exe", r"C:\Games ü\mangrove.exe"),
            ("C:/Games ü/mangrove.exe", r"C:\Games ü\mangrove.exe"),
            (r"\\?\UNC\server\share\mangrove.exe", r"\\server\share\mangrove.exe"),
            ("//server/share/mangrove.exe", r"\\server\share\mangrove.exe"),
        ] {
            assert_eq!(lookup_name(input).unwrap(), expected, "{input}");
        }
        for invalid in [
            "mangrove.exe",
            r"C:mangrove.exe",
            r"\Games\mangrove.exe",
            r"\\.\pipe\mangrove",
            r"\\?\GLOBALROOT\Device\mangrove",
            r"\\?\C:\Games.\mangrove.exe",
            "C:\\foo\0bar.exe",
        ] {
            assert!(lookup_name(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn an_nvapi_string_reads_back_to_its_terminator() {
        assert_eq!(untext(&text(r"C:\Games\mangrove.exe").unwrap()), r"C:\Games\mangrove.exe");
        assert_eq!(untext(&[0; 2048]), "");
    }

    /// The profile is read and written only with `LARP_NV_PROFILE=1`; unset
    /// (the default on every card) and anything else leave the database alone.
    #[test]
    fn the_profile_switch_is_on_only_at_1() {
        assert!(!on(None));
        assert!(!on(Some("0")));
        assert!(!on(Some("")));
        assert!(!on(Some("on")));
        assert!(on(Some("1")));
        assert!(on(Some(" 1 ")));
    }
}
