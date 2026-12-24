//! Checks of the PC before the game starts: the Windows settings and running programs the usual
//! crashes and slowdowns come from (pagefile, hardware GPU scheduling, driver age, overlays and controller remappers, RAM and disk),
//! each with its fix where one can be applied from here. The launcher (`play.rs`) writes every
//! check to its log, so a tester's log says how the PC is set, and asks before any fix.
//!
//! After the PC Setup page of skuza-oss/vodka's launcher (`launcher/src-tauri/src/pcsetup.rs`,
//! GPL-3.0), written again for this launcher: the same checks, thresholds and registry values.
//! Read through `reg.exe` and `tasklist.exe`, which every Windows has.

use std::os::windows::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Stdio};

/// `CREATE_NO_WINDOW`.
const NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    Warn,
    Bad,
    /// Could not be read.
    Unknown,
}

/// A change that puts a check right: `program` with `args`, as administrator or not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fix {
    /// What the change is, for the dialog.
    pub what: &'static str,
    pub program: &'static str,
    pub args: String,
    /// Windows asks for administrator rights.
    pub admin: bool,
    /// It takes effect after a restart of Windows.
    pub restart: bool,
}

#[derive(Clone, Debug)]
pub struct Check {
    pub id: &'static str,
    pub title: &'static str,
    pub status: Status,
    pub detail: String,
    pub fix: Option<Fix>,
}

impl Check {
    fn new(id: &'static str, title: &'static str, status: Status, detail: impl Into<String>) -> Check {
        Check { id, title, status, detail: detail.into(), fix: None }
    }

    fn fix(mut self, fix: Fix) -> Check {
        if matches!(self.status, Status::Warn | Status::Bad) {
            self.fix = Some(fix);
        }
        self
    }

    /// One line for the log.
    pub fn line(&self) -> String {
        let status = match self.status {
            Status::Ok => "ok",
            Status::Warn => "warning",
            Status::Bad => "problem",
            Status::Unknown => "not read",
        };
        format!("PC check: {}: {status}: {}", self.title, self.detail)
    }
}

/// What the checks go by.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// Hardware adapters (not Windows' software one).
    pub adapters: u32,
    /// The PCI vendor of the adapter with the most memory of its own (0x10de NVIDIA).
    pub vendor: u32,
    /// Its user-mode driver's version, as DXGI gives it.
    pub driver: Option<u64>,
    /// Whether it has heaps in its own memory that the processor maps
    /// (`D3D12_OPTIONS16.GPUUploadHeapSupported`: Resizable BAR on and used); `None`: not
    /// asked or no answer.
    pub upload_heaps: Option<bool>,
    /// The lanes of an NVIDIA card's PCIe link now, and the most the card and its slot have
    /// ([`link_width`]); `None`: another vendor's card, or no answer.
    pub link: Option<(u32, u32)>,
    /// The PC's memory in GB (0: not read).
    pub ram_gb: f64,
}

const NVIDIA: u32 = 0x10de;

/// The oldest NVIDIA driver without a warning (DLSS 4 and frame generation, fewer driver resets).
const MIN_NVIDIA_DRIVER: (u32, u32) = (572, 16);

const MEMORY_KEY: &str = r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management";
const GRAPHICS_KEY: &str = r"HKLM\SYSTEM\CurrentControlSet\Control\GraphicsDrivers";

/// `program`'s standard output; no standard handle of this process's is given to it (after
/// `FreeConsole` they are stale).
fn run(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .creation_flags(NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The data of value `name` under `key` as `reg query` prints it.
fn reg_value(key: &str, name: &str) -> Option<String> {
    parse_reg_value(&run("reg.exe", &["query", key, "/v", name])?, name)
}

fn parse_reg_value(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix(name)?.trim_start();
        let (kind, data) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        kind.starts_with("REG_").then(|| data.trim().to_owned())
    })
}

fn dword(data: &str) -> Option<u32> {
    u32::from_str_radix(data.trim().trim_start_matches("0x"), 16).ok()
}

/// Lower-case image names of the running processes.
fn processes() -> Vec<String> {
    run("tasklist.exe", &["/FO", "CSV", "/NH"])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().strip_prefix('"')?.split('"').next().map(str::to_ascii_lowercase))
        .collect()
}

/// Whether `adapter` has GPU upload heaps (`D3D12_OPTIONS16`), from a device made for the
/// question; `None` if none could be made or the runtime does not know the question. The
/// launcher is the game's program, so it asks through the same D3D12 runtime (its exports name
/// the package's).
fn upload_heaps(adapter: &windows::Win32::Graphics::Dxgi::IDXGIAdapter1) -> Option<bool> {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_FEATURE_D3D12_OPTIONS16, D3D12_FEATURE_DATA_D3D12_OPTIONS16, D3D12CreateDevice, ID3D12Device,
    };
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: a device made on a live adapter and asked one question into a struct of its size.
    unsafe {
        D3D12CreateDevice(adapter, D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
        let device = device?;
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
        device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS16, (&raw mut options).cast(), size_of_val(&options) as u32)
            .ok()?;
        Some(options.GPUUploadHeapSupported.as_bool())
    }
}

/// The PC's adapters, driver and memory.
pub fn facts() -> Facts {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIDevice, IDXGIFactory1};
    use windows::core::Interface as _;
    let mut facts = Facts::default();
    // SAFETY: DXGI's own calls.
    unsafe {
        if let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() {
            let mut most = 0u64;
            let mut chosen = None;
            for i in 0..8 {
                let Ok(adapter) = factory.EnumAdapters1(i) else { break };
                let Ok(desc) = adapter.GetDesc1() else { continue };
                if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                    continue;
                }
                facts.adapters += 1;
                let memory = desc.DedicatedVideoMemory as u64;
                if facts.adapters == 1 || memory > most {
                    most = memory;
                    facts.vendor = desc.VendorId;
                    facts.driver = adapter.CheckInterfaceSupport(&IDXGIDevice::IID).ok().map(|v| v as u64);
                    chosen = Some(adapter);
                }
            }
            facts.upload_heaps = chosen.as_ref().and_then(|a| upload_heaps(a));
        }
    }
    if facts.vendor == NVIDIA {
        facts.link = link_width();
    }
    #[repr(C)]
    struct MemoryStatus {
        length: u32,
        load: u32,
        total_phys: u64,
        rest: [u64; 6],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
    }
    let mut status = MemoryStatus { length: size_of::<MemoryStatus>() as u32, load: 0, total_phys: 0, rest: [0; 6] };
    // SAFETY: the structure is `MEMORYSTATUSEX`, its length set.
    if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
        facts.ram_gb = status.total_phys as f64 / (1u64 << 30) as f64;
    }
    facts
}

/// GB free for this user on the drive of `path`.
fn free_gb(path: &Path) -> Option<f64> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(dir: *const u16, free_to_caller: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    }
    let dir = path.ancestors().find(|p| p.is_dir())?;
    let wide: Vec<u16> = dir.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    let mut free = 0u64;
    // SAFETY: a terminated string and one output; the others may be null.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free as f64 / (1u64 << 30) as f64)
}

/// NVIDIA's version (572.16) from the user-mode driver's (32.0.15.7216).
pub(crate) fn nvidia_version(umd: u64) -> (u32, u32) {
    let c = ((umd >> 16) & 0xffff) as u32;
    let d = (umd & 0xffff) as u32;
    let joined = (c % 10) * 10000 + d;
    (joined / 100, joined % 100)
}

/// How the pagefile is set, from the `PagingFiles` value.
#[derive(Debug, PartialEq, Eq)]
enum Pagefile {
    /// No pagefile.
    None,
    /// Windows sizes it.
    Managed,
    /// A fixed largest size in MB, the largest of the files.
    Custom(u64),
}

fn parse_pagefile(data: &str) -> Pagefile {
    let mut largest = None;
    // `reg query` prints the strings of a REG_MULTI_SZ with `\0` between them.
    for entry in data.split("\\0").map(str::trim).filter(|e| !e.is_empty()) {
        let numbers: Vec<u64> = entry.split_whitespace().skip(1).filter_map(|n| n.parse().ok()).collect();
        match numbers.as_slice() {
            [] | [0, 0] | [0] => return Pagefile::Managed,
            [.., max] => largest = Some(largest.unwrap_or(0).max(*max)),
        }
    }
    largest.map_or(Pagefile::None, Pagefile::Custom)
}

fn check_pagefile(facts: &Facts) -> Check {
    let title = "Windows pagefile";
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let fix = Fix {
        what: "set the pagefile to System managed",
        program: "reg.exe",
        args: format!("add \"{MEMORY_KEY}\" /v PagingFiles /t REG_MULTI_SZ /d \"{drive}\\pagefile.sys 0 0\" /f"),
        admin: true,
        restart: true,
    };
    match reg_value(MEMORY_KEY, "PagingFiles").map(|d| parse_pagefile(&d)) {
        Some(Pagefile::Managed) => Check::new("pagefile", title, Status::Ok, "System managed: Windows grows it when the game needs more memory."),
        // A fixed size at least the PC's RAM (16 GB or more) holds what the game commits.
        Some(Pagefile::Custom(mb)) if mb >= ((facts.ram_gb.max(16.0) * 1024.0) as u64) => {
            Check::new("pagefile", title, Status::Ok, format!("Custom, up to {} GB.", mb / 1024))
        }
        Some(Pagefile::Custom(mb)) => Check::new(
            "pagefile",
            title,
            Status::Bad,
            format!("Custom and small (up to {} GB): shader compiling and the game can close without a message when it runs out.", mb / 1024),
        )
        .fix(fix),
        Some(Pagefile::None) => Check::new("pagefile", title, Status::Bad, "Turned off. The game needs one: it is likely to close without a message.").fix(fix),
        None => Check::new("pagefile", title, Status::Unknown, "Could not be read."),
    }
}

fn check_driver(facts: &Facts) -> Option<Check> {
    if facts.vendor != NVIDIA {
        return None;
    }
    let (major, minor) = nvidia_version(facts.driver?);
    let title = "NVIDIA driver";
    let detail = format!("Version {major}.{minor:02}.");
    Some(if (major, minor) >= MIN_NVIDIA_DRIVER {
        Check::new("driver", title, Status::Ok, detail)
    } else {
        Check::new(
            "driver",
            title,
            Status::Warn,
            format!("{detail} Older than {}.{:02}: update it for DLSS 4, frame generation and fewer driver resets.", MIN_NVIDIA_DRIVER.0, MIN_NVIDIA_DRIVER.1),
        )
    })
}

/// On a PC with two GPUs the layer picks the faster one itself (`larp-gpu` asks DXGI for the
/// adapters by high performance first), so Windows' per-program GPU preference, which vodka's
/// launcher sets, changes nothing here: said in the log, no fix.
fn check_gpus(facts: &Facts) -> Option<Check> {
    (facts.adapters >= 2).then(|| Check::new("gpus", "GPUs", Status::Ok, format!("{} in this PC: the game runs on the fastest one.", facts.adapters)))
}

/// The lanes of the PCIe link of the NVIDIA card with the most memory (the one [`facts`] takes
/// as the game's), now and the most (`nvidia-smi`, which comes with the driver and needs no
/// administrator rights; the game's own log has the same line 45 s into a run). The width
/// alone: the link's generation drops by itself while the card idles, as it does here before
/// the game starts. No answer within 4 s is no answer, and `nvidia-smi` is ended.
fn link_width() -> Option<(u32, u32)> {
    let mut child = Command::new("nvidia-smi")
        .args(["--query-gpu=memory.total,pcie.link.width.current,pcie.link.width.max", "--format=csv,noheader,nounits"])
        .creation_flags(NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // (Its answer is a line a card: far under what the pipe holds, so it ends without a reader.)
    let until = std::time::Instant::now() + std::time::Duration::from_secs(4);
    while child.try_wait().ok()?.is_none() {
        if std::time::Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let mut said = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut said).ok()?;
    parse_link(&said)
}

/// `(now, most)` of the card with the most memory, from `nvidia-smi`'s lines of `memory, width,
/// widest`; `None` when no line reads as three numbers.
fn parse_link(text: &str) -> Option<(u32, u32)> {
    text.lines()
        .filter_map(|line| {
            let mut numbers = line.split(',').map(|n| n.trim().parse::<u32>().ok());
            Some((numbers.next()??, numbers.next()??, numbers.next()??))
        })
        .max_by_key(|&(memory, _, _)| memory)
        .map(|(_, now, most)| (now, most))
}

/// The id of [`check_link`]'s check: a notice of its own, once ([`crate::play`]).
pub const LINK: &str = "link";

/// The card's PCIe link: a card on a riser, loose in its slot or sharing its lanes with an M.2
/// drive runs on 1 to 4 of its 16. (A slot wired for 4 lanes may be reported as 4 of 4, which
/// this does not warn of: the most is what the card and the PC have together.) Each frame's buffers, the
/// textures that stream in and what the card keeps in the PC's memory all cross that link. One
/// tester's 12 GB card ran on 1 lane of 16 through two sessions (12-13) and needed about twice
/// the card time a frame of another tester's card of the same class; that the link is the cause
/// there is not yet shown by a run on 16 lanes. Their card sits in the right slot (the owner, 12-17)
/// and the driver's widest says 16 too, so the text does not send anyone to another slot; its
/// width changed between sessions (1 lane, later 2). A warning at 4 lanes or fewer of 16 or more: a
/// laptop's card on all 4 or 8 lanes of its own is as built. Put right in the PC, not from here.
fn check_link(facts: &Facts) -> Option<Check> {
    let (now, most) = facts.link?;
    let title = "Graphics card slot";
    Some(if most >= 16 && (1..=4).contains(&now) {
        Check::new(
            LINK,
            title,
            Status::Warn,
            format!(
                "The card's PCIe link runs on {now} of {most} lanes, so everything the game sends to the card each \
                 frame crosses a narrow link, which can cost a large part of the frame rate. The slot itself offers \
                 {most}, so it is the right one, but the other lanes do not come up. First switch the PC off at the power \
                 supply for 30 seconds. Then, in the BIOS, set that slot to x16 or Auto and its speed to Gen 3, or install \
                 the newest BIOS. If nothing helps, it is the contact: a riser cable, dust on the card's contacts, or a \
                 bent pin in the processor's socket."
            ),
        )
    } else {
        Check::new(LINK, title, Status::Ok, format!("The card's PCIe link runs on {now} of its {most} lanes."))
    })
}

/// The id of [`check_rebar`]'s check: a notice of its own, once ([`crate::play`]).
pub const REBAR: &str = "rebar";

/// Resizable BAR: without it the card has no heaps the processor writes straight into, and the
/// game feeds its graphics heap through a copy each frame (one tester: 7.8 ms a frame preparing
/// against 2.9-4.6 ms on PCs with it). Turned on in the PC's firmware (UEFI/BIOS), not from here.
fn check_rebar(facts: &Facts) -> Option<Check> {
    let title = "Resizable BAR";
    Some(match facts.upload_heaps? {
        true => Check::new(REBAR, title, Status::Ok, "On: the card's memory is written straight from the processor."),
        false => Check::new(
            REBAR,
            title,
            Status::Warn,
            "Off: the card has no memory the processor writes straight into (no GPU upload heaps), so the game copies \
             more each frame, which costs frame time. Turn on Resizable BAR (also called Smart Access Memory or Re-Size BAR \
             Support; it needs Above 4G Decoding and UEFI boot, no CSM) in the PC's UEFI/BIOS settings, then start the \
             game again. Before turning CSM off, check that Windows is installed in UEFI mode: in System Information \
             (msinfo32), BIOS Mode must say UEFI. A Windows installed in Legacy mode (an MBR disk) does not start with \
             CSM off; leave the setting as it is on such a PC.",
        ),
    })
}

fn check_hags(facts: &Facts) -> Option<Check> {
    if facts.vendor != NVIDIA {
        return None;
    }
    let title = "Hardware-accelerated GPU scheduling";
    Some(match reg_value(GRAPHICS_KEY, "HwSchMode").and_then(|d| dword(&d)) {
        Some(2) => Check::new("hags", title, Status::Ok, "On (DLSS frame generation needs it)."),
        _ => Check::new("hags", title, Status::Warn, "Off: DLSS frame generation cannot run without it.").fix(Fix {
            what: "turn on hardware-accelerated GPU scheduling",
            program: "reg.exe",
            args: format!("add \"{GRAPHICS_KEY}\" /v HwSchMode /t REG_DWORD /d 2 /f"),
            admin: true,
            restart: true,
        }),
    })
}

const REMAPPERS: &[(&str, &str)] = &[
    ("ds4windows.exe", "DS4Windows"),
    ("dsx.exe", "DSX"),
    ("rewasd.exe", "reWASD"),
    ("rewasdengine.exe", "reWASD"),
    ("x360ce.exe", "x360ce"),
    ("joytokey.exe", "JoyToKey"),
    ("antimicrox.exe", "AntiMicroX"),
];
const OVERLAYS: &[(&str, &str)] = &[("rtss.exe", "RivaTuner Statistics Server"), ("msiafterburner.exe", "MSI Afterburner")];

fn running(list: &[(&str, &'static str)], procs: &[String]) -> Vec<&'static str> {
    let mut found: Vec<&'static str> = list.iter().filter(|(exe, _)| procs.iter().any(|p| p == exe)).map(|(_, n)| *n).collect();
    found.dedup();
    found
}

fn check_remappers(procs: &[String]) -> Check {
    let title = "Controller remappers";
    let found = running(REMAPPERS, procs);
    if found.is_empty() {
        Check::new("remappers", title, Status::Ok, "None running.")
    } else {
        Check::new(
            "remappers",
            title,
            Status::Warn,
            format!(
                "{} running: it can swap triggers and bumpers or send each button twice. Close it while playing (Xbox, PlayStation and most pads are read directly).",
                found.join(", ")
            ),
        )
    }
}

fn check_overlays(procs: &[String]) -> Check {
    let title = "Overlays";
    let found = running(OVERLAYS, procs);
    if found.is_empty() {
        Check::new("overlays", title, Status::Ok, "None running.")
    } else {
        Check::new(
            "overlays",
            title,
            Status::Warn,
            format!("{} running: its overlay can crash frame generation or cost frames. Close it if you have problems.", found.join(", ")),
        )
    }
}

fn check_memory(facts: &Facts, cache_dir: &Path) -> Check {
    let title = "Memory and disk";
    let mut notes = Vec::new();
    let mut status = Status::Ok;
    if facts.ram_gb > 0.0 {
        if facts.ram_gb < 15.0 {
            status = Status::Warn;
            notes.push(format!("{:.0} GB of RAM: the game needs 16 GB or more; keep the pagefile System managed and close other programs.", facts.ram_gb));
        } else {
            notes.push(format!("{:.0} GB of RAM.", facts.ram_gb));
        }
    }
    if let Some(free) = free_gb(cache_dir) {
        if free < 20.0 {
            status = Status::Warn;
            notes.push(format!("Only {free:.0} GB free on the shader cache's drive: keep at least 20 GB free."));
        } else {
            notes.push(format!("{free:.0} GB free on the shader cache's drive."));
        }
    }
    if notes.is_empty() {
        status = Status::Unknown;
        notes.push("Could not be read.".to_owned());
    }
    Check::new("memory", title, status, notes.join(" "))
}

/// Every check, for a shader cache in `cache_dir`.
pub fn checks(cache_dir: &Path) -> Vec<Check> {
    let facts = facts();
    let procs = processes();
    let mut checks = vec![check_pagefile(&facts)];
    checks.extend(check_gpus(&facts));
    checks.extend(check_driver(&facts));
    checks.extend(check_hags(&facts));
    checks.extend(check_rebar(&facts));
    checks.extend(check_link(&facts));
    checks.push(check_remappers(&procs));
    checks.push(check_overlays(&procs));
    checks.push(check_memory(&facts, cache_dir));
    checks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pagefile_values_are_read() {
        assert_eq!(parse_pagefile(r"?:\pagefile.sys"), Pagefile::Managed);
        assert_eq!(parse_pagefile(r"C:\pagefile.sys 0 0"), Pagefile::Managed);
        assert_eq!(parse_pagefile(r"C:\pagefile.sys 16 4096"), Pagefile::Custom(4096));
        assert_eq!(parse_pagefile(r"C:\pagefile.sys 1024 2048\0D:\pagefile.sys 8192 32768"), Pagefile::Custom(32768));
        assert_eq!(parse_pagefile(""), Pagefile::None);
    }

    #[test]
    fn registry_values_are_read() {
        let text = "\r\nHKEY_LOCAL_MACHINE\\SYSTEM\\...\\GraphicsDrivers\r\n    HwSchMode    REG_DWORD    0x2\r\n\r\n";
        assert_eq!(parse_reg_value(text, "HwSchMode").as_deref(), Some("0x2"));
        assert_eq!(dword("0x2"), Some(2));
        assert_eq!(parse_reg_value(text, "Other"), None);
        // An empty value still has its kind.
        let empty = "\r\nHKEY_LOCAL_MACHINE\\...\\Memory Management\r\n    PagingFiles    REG_MULTI_SZ    \r\n";
        assert_eq!(parse_reg_value(empty, "PagingFiles").as_deref(), Some(""));
        // A longer name that starts with the one asked for is not it.
        let longer = "    PagingFilesOld    REG_MULTI_SZ    x\r\n";
        assert_eq!(parse_reg_value(longer, "PagingFiles"), None);
    }

    #[test]
    fn nvidia_versions_are_read() {
        // 32.0.15.7216 is 572.16.
        let umd = (32u64 << 48) | (15 << 16) | 7216;
        assert_eq!(nvidia_version(umd), (572, 16));
        // 32.0.15.9144 is 591.44.
        assert_eq!(nvidia_version((32u64 << 48) | (15 << 16) | 9144), (591, 44));
    }

    #[test]
    fn resizable_bar_is_a_warning_without_a_fix_only_when_off() {
        let facts = |upload_heaps| Facts { upload_heaps, ..Facts::default() };
        assert!(check_rebar(&facts(None)).is_none());
        let on = check_rebar(&facts(Some(true))).expect("a check");
        assert_eq!((on.id, on.status), (REBAR, Status::Ok));
        let off = check_rebar(&facts(Some(false))).expect("a check");
        assert_eq!((off.id, off.status), (REBAR, Status::Warn));
        assert!(off.fix.is_none() && off.detail.contains("UEFI/BIOS"));
        // The advice says what to check before CSM goes off.
        assert!(off.detail.contains("msinfo32"));
    }

    #[test]
    fn the_link_is_read_and_warned_of_at_four_lanes_or_fewer_of_sixteen() {
        assert_eq!(parse_link("12282, 1, 16\r\n"), Some((1, 16)));
        // Two NVIDIA cards: the one with the most memory, as `facts` takes the game's.
        assert_eq!(parse_link("8192, 4, 16\n16303, 16, 16\n"), Some((16, 16)));
        assert_eq!(parse_link("16303, 4, 16\n8192, 16, 16\n"), Some((4, 16)));
        assert_eq!(parse_link("8151, [N/A], [N/A]\n"), None);
        assert_eq!(parse_link("1, 16\n"), None);
        assert_eq!(parse_link(""), None);
        let facts = |link| Facts { link, ..Facts::default() };
        assert!(check_link(&facts(None)).is_none());
        for (link, status) in [
            ((1, 16), Status::Warn),
            ((4, 16), Status::Warn),
            ((8, 16), Status::Ok),
            ((16, 16), Status::Ok),
            // A laptop's card on every lane it has.
            ((4, 4), Status::Ok),
            ((4, 8), Status::Ok),
            ((0, 16), Status::Ok),
        ] {
            let check = check_link(&facts(Some(link))).expect("a check");
            assert_eq!((check.id, check.status), (LINK, status), "{link:?}");
            assert!(check.fix.is_none());
        }
    }

    #[test]
    fn a_fix_is_kept_only_for_a_fault() {
        let fix = Fix { what: "x", program: "reg.exe", args: String::new(), admin: false, restart: false };
        assert!(Check::new("a", "A", Status::Ok, "").fix(fix.clone()).fix.is_none());
        assert!(Check::new("a", "A", Status::Warn, "").fix(fix).fix.is_some());
    }

    #[test]
    fn running_programs_are_named_once() {
        let procs = vec!["rewasd.exe".to_owned(), "rewasdengine.exe".to_owned(), "explorer.exe".to_owned()];
        assert_eq!(running(REMAPPERS, &procs), vec!["reWASD"]);
        assert!(running(OVERLAYS, &procs).is_empty());
    }
}
