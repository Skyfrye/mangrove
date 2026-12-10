//! The PC scan: what the launcher reads of this PC's hardware before the game starts, for the rule
//! table (`autoset.rs`) and for the logs (one `PC scan:` block in launcher.log and play.log), so a
//! tester's log says what the PC is.
//!
//! Read here: the graphics cards (DXGI: name, vendor, own memory, the system's budget for the
//! game's card, the user-mode driver's version; integrated or not), the power
//! (a battery, on mains or not), the processor (its name from the registry; cores, logical
//! processors, core classes and the level 3 caches from `GetLogicalProcessorInformationEx`), the
//! PC's memory (total and free), the main display (its mode, and from its EDID the refresh range
//! and whether it carries AMD's FreeSync block; Windows' variable refresh rate setting) and
//! hardware-accelerated GPU scheduling.
//!
//! The parts that turn bytes into facts ([`parse_topology`], [`parse_edid`], [`rtx_series`],
//! [`integrated_by_name`]) are plain functions with tests; [`scan`] only asks Windows.
//!
//! The RTX series from a card's name and the integrated-graphics names are ported by hand from
//! Ignition (github.com/zro-zro-zro-zro/Ignition ed653a5, MIT, `LarpSettings.cs` `Describe`,
//! `Hardware.cs` `Describe`), with the workstation names (Ada, Blackwell) added.

use std::fmt::Write as _;

pub const NVIDIA: u32 = 0x10de;
pub const AMD: u32 = 0x1002;
pub const INTEL: u32 = 0x8086;

/// One graphics adapter as DXGI lists it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Gpu {
    pub name: String,
    pub vendor: u32,
    /// Memory of its own, MB.
    pub own_mb: u64,
    /// The system's budget for one process on it now, MB (`QueryVideoMemoryInfo`, local).
    pub budget_mb: Option<u64>,
    /// The user-mode driver's version (`CheckInterfaceSupport`).
    pub driver: Option<u64>,
    /// Built into the processor.
    pub integrated: bool,
}

impl Gpu {
    pub fn vendor_name(&self) -> &'static str {
        match self.vendor {
            NVIDIA => "NVIDIA",
            AMD => "AMD",
            INTEL => "Intel",
            _ => "other vendor",
        }
    }

    /// The NVIDIA RTX series (20, 30, 40, 50) from the name; `None` for another card or a name
    /// that does not say.
    pub fn rtx_series(&self) -> Option<u32> {
        if self.vendor == NVIDIA { rtx_series(&self.name) } else { None }
    }

    /// The driver's version as its vendor writes it: NVIDIA's 621.47, else the four numbers.
    pub fn driver_text(&self) -> Option<String> {
        let v = self.driver?;
        Some(if self.vendor == NVIDIA {
            let (a, b) = crate::pcsetup::nvidia_version(v);
            format!("{a}.{b:02}")
        } else {
            format!("{}.{}.{}.{}", v >> 48, (v >> 32) & 0xffff, (v >> 16) & 0xffff, v & 0xffff)
        })
    }
}

/// The battery as Windows reports it (`GetSystemPowerStatus`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Power {
    /// A battery is there (a laptop's, or a UPS Windows sees as one).
    pub battery: bool,
    /// On mains power; `None`: Windows does not know.
    pub on_mains: Option<bool>,
    pub percent: Option<u8>,
}

/// The processors as `GetLogicalProcessorInformationEx` describes them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Topology {
    pub cores: u32,
    pub logical: u32,
    pub packages: u32,
    /// Cores of each efficiency class (higher: faster), the fastest first.
    pub classes: Vec<(u8, u32)>,
    /// Each level 3 cache: its size in KB and the logical processors that share it.
    pub l3: Vec<(u32, u32)>,
}

impl Topology {
    /// Cores of two or more classes: Intel's performance and efficient cores.
    pub fn hybrid(&self) -> bool {
        self.classes.len() > 1
    }

    /// Level 3 caches of different sizes: one of AMD's dual-CCD X3D parts (the V-cache on one CCD).
    pub fn uneven_l3(&self) -> bool {
        self.l3.len() > 1 && self.l3.iter().any(|c| c.0 != self.l3[0].0)
    }
}

/// The main display.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Display {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
    /// From its EDID.
    pub edid: Option<Edid>,
    /// Windows' "Variable refresh rate" setting (`VRROptimizeEnable`); `None`: not set.
    pub windows_vrr: Option<bool>,
}

/// What the scan reads of a display's EDID.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Edid {
    pub name: Option<String>,
    /// The vertical refresh range of its range limits, Hz.
    pub range: Option<(u32, u32)>,
    /// AMD's FreeSync data block in its CTA extension.
    pub freesync: bool,
}

/// Everything the scan read; a part it could not read is empty.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scan {
    /// The card the game runs on: the first hardware adapter by high performance (as the layer
    /// picks it), else the one with the most memory of its own.
    pub card: Option<Gpu>,
    /// The other hardware adapters.
    pub others: Vec<Gpu>,
    pub power: Option<Power>,
    pub cpu: Option<String>,
    pub topology: Option<Topology>,
    pub ram_mb: u64,
    pub ram_free_mb: u64,
    pub display: Option<Display>,
    /// Hardware-accelerated GPU scheduling: `Some(true)` on, `Some(false)` off, `None` not set.
    pub hags: Option<bool>,
}

impl Scan {
    /// MB of the game's card's own memory, 0 when not known.
    pub fn card_mb(&self) -> u64 {
        self.card.as_ref().map_or(0, |c| c.own_mb)
    }

    /// A laptop, and what says so: the card's name (`Laptop GPU`, `Mobile`, `Max-Q`), or a battery
    /// beside an integrated GPU. A battery alone can be a desktop's UPS.
    pub fn laptop(&self) -> Option<&'static str> {
        let name = self.card.as_ref().map(|c| c.name.to_ascii_lowercase()).unwrap_or_default();
        if name.contains("laptop") || name.contains("mobile") || name.contains("max-q") {
            return Some("the card's name says so");
        }
        let battery = self.power.is_some_and(|p| p.battery);
        let igpu = self.others.iter().any(|g| g.integrated);
        (battery && igpu).then_some("a battery and a GPU in the processor")
    }

    /// On battery power now.
    pub fn on_battery(&self) -> bool {
        self.power.is_some_and(|p| p.battery && p.on_mains == Some(false))
    }

    /// The block for the logs, each line starting `PC scan:`.
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut line = |s: String| out.push(format!("PC scan: {s}"));
        match &self.card {
            Some(c) => {
                let mut s = format!("card: {} ({}", c.name, c.vendor_name());
                if let Some(r) = c.rtx_series() {
                    let _ = write!(s, ", RTX {r} series");
                }
                let _ = write!(s, "), {} MB of its own", c.own_mb);
                if let Some(b) = c.budget_mb {
                    let _ = write!(s, ", the system's budget {b} MB");
                }
                if let Some(d) = c.driver_text() {
                    let _ = write!(s, ", driver {d}");
                }
                line(s);
            }
            None => line("card: not read".to_owned()),
        }
        if !self.others.is_empty() {
            let list: Vec<String> = self
                .others
                .iter()
                .map(|g| format!("{} ({}{} MB of its own)", g.name, if g.integrated { "in the processor, " } else { "" }, g.own_mb))
                .collect();
            let hybrid = self.others.iter().any(|g| g.integrated) && self.card.as_ref().is_some_and(|c| !c.integrated);
            line(format!("other GPUs: {}{}", list.join("; "), if hybrid { ": a hybrid PC (a card and a GPU in the processor)" } else { "" }));
        }
        let kind = match self.laptop() {
            Some(why) => format!("laptop ({why})"),
            None => "desktop (no sign of a laptop)".to_owned(),
        };
        let power = match self.power {
            None => "power not read".to_owned(),
            Some(p) if !p.battery => "no battery".to_owned(),
            Some(p) => format!(
                "battery{}, {}",
                p.percent.map(|v| format!(" {v} %")).unwrap_or_default(),
                match p.on_mains {
                    Some(true) => "on mains power",
                    Some(false) => "ON BATTERY",
                    None => "mains not known",
                }
            ),
        };
        line(format!("PC: {kind}; {power}"));
        let mut cpu = self.cpu.clone().unwrap_or_else(|| "processor's name not read".to_owned());
        if let Some(t) = &self.topology {
            let _ = write!(cpu, ": {} cores, {} logical processors", t.cores, t.logical);
            if t.packages > 1 {
                let _ = write!(cpu, ", {} sockets", t.packages);
            }
            if t.hybrid() {
                let classes: Vec<String> = t.classes.iter().map(|(c, n)| format!("{n} of class {c}")).collect();
                let _ = write!(cpu, "; hybrid: {} (the highest class the fastest)", classes.join(", "));
            } else {
                cpu.push_str("; one kind of core");
            }
            if !t.l3.is_empty() {
                let caches: Vec<String> = t.l3.iter().map(|(kb, n)| format!("{} MB for {n} logical", kb / 1024)).collect();
                let _ = write!(cpu, "; L3: {}", caches.join(", "));
                if t.uneven_l3() {
                    cpu.push_str(" (uneven: the larger cache on part of the cores, as AMD's dual-CCD X3D parts)");
                }
            }
        }
        line(format!("CPU: {cpu}"));
        if self.ram_mb > 0 {
            line(format!("RAM: {:.1} GB, {:.1} GB free now", self.ram_mb as f64 / 1024.0, self.ram_free_mb as f64 / 1024.0));
        } else {
            line("RAM: not read".to_owned());
        }
        match &self.display {
            Some(d) => {
                let mut s = format!("display: {}x{} at {} Hz", d.width, d.height, d.hz);
                match &d.edid {
                    Some(e) => {
                        if let Some(n) = &e.name {
                            let _ = write!(s, " ({n})");
                        }
                        match e.range {
                            Some((lo, hi)) => {
                                let _ = write!(s, "; EDID range {lo}-{hi} Hz");
                            }
                            None => s.push_str("; no EDID range"),
                        }
                        let _ = write!(s, ", FreeSync block {}", if e.freesync { "yes" } else { "no" });
                    }
                    None => s.push_str("; EDID not read"),
                }
                let _ = write!(s, "; variable refresh: {}", self.vrr());
                let _ = write!(
                    s,
                    "; Windows' variable refresh rate setting {}",
                    match d.windows_vrr {
                        Some(true) => "on",
                        Some(false) => "off",
                        None => "not set",
                    }
                );
                line(s);
            }
            None => line("display: not read".to_owned()),
        }
        line(format!(
            "hardware-accelerated GPU scheduling: {}",
            match self.hags {
                Some(true) => "on",
                Some(false) => "off",
                None => "not set (Windows' default)",
            }
        ));
        out
    }

    /// Whether the main display can vary its refresh, as far as its EDID says: `likely` with AMD's
    /// FreeSync block (G-Sync Compatible displays carry it too), `possible` with a refresh range
    /// wider than 20 Hz reaching the current refresh, else `not known`. Whether the driver has it on
    /// for the game is not readable here.
    pub fn vrr(&self) -> &'static str {
        let Some(d) = &self.display else { return "not known" };
        match &d.edid {
            Some(e) if e.freesync => "likely (FreeSync block)",
            Some(Edid { range: Some((lo, hi)), .. }) if hi.saturating_sub(*lo) > 20 && *hi >= d.hz => "possible (refresh range)",
            _ => "not known",
        }
    }
}

/// The RTX series from a card's name: `RTX 5080` 50, `RTX 4070 Ti` 40, `RTX 3070 Laptop GPU` 30;
/// the workstation cards by their architecture (`RTX 3000 Ada` 40, `RTX PRO 6000 Blackwell` 50).
pub fn rtx_series(name: &str) -> Option<u32> {
    let n = name.to_ascii_uppercase();
    let at = n.find("RTX")?;
    if n.contains("BLACKWELL") {
        return Some(50);
    }
    if n.contains(" ADA") {
        return Some(40);
    }
    let digits: String = n[at + 3..].trim_start().chars().take_while(char::is_ascii_digit).collect();
    if digits.len() != 4 {
        return None;
    }
    let series: u32 = digits[..2].parse().ok()?;
    (series % 10 == 0 && (20..=90).contains(&series)).then_some(series)
}

/// A GPU in the processor, by its name: Intel's (not Arc), AMD's "Radeon Graphics", "Vega N
/// Graphics", "Radeon 780M" and the like (Ignition's list).
pub fn integrated_by_name(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    let n = n.trim();
    if n.contains("INTEL") {
        return !n.contains("ARC");
    }
    if n.contains("AMD") || n.contains("RADEON") {
        let plain = matches!(n, "AMD RADEON GRAPHICS" | "AMD RADEON(TM) GRAPHICS");
        let vega = n.contains("VEGA") && n.ends_with("GRAPHICS");
        // `Radeon(TM) 780M`, `Radeon 890M`: a number and an M.
        let m = n.split_whitespace().any(|w| w.len() >= 4 && w.ends_with('M') && w[..w.len() - 1].chars().all(|c| c.is_ascii_digit()));
        return plain || vega || m;
    }
    false
}

/// [`Topology`] from `GetLogicalProcessorInformationEx(RelationAll)`'s records: each is
/// `Relationship` (u32), `Size` (u32), then for a core (0) `PROCESSOR_RELATIONSHIP` (flags,
/// efficiency class, 20 reserved bytes, `GroupCount` at +30, `GROUP_AFFINITY`s of 16 bytes at
/// +32), for a cache (2) `CACHE_RELATIONSHIP` (level at +8, size at +12, `GroupCount` at +38, 0
/// on older Windows, masks at +40), for a package (3) a `PROCESSOR_RELATIONSHIP`.
pub fn parse_topology(buf: &[u8]) -> Topology {
    let u16_at = |at: usize| buf.get(at..at + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |at: usize| buf.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let u64_at = |at: usize| buf.get(at..at + 8).map_or(0, |b| u64::from_le_bytes(b.try_into().unwrap_or_default()));
    let masks = |at: usize, count: usize, end: usize| -> u32 {
        (0..count.max(1)).map(|i| at + i * 16).filter(|&m| m + 8 <= end).map(|m| u64_at(m).count_ones()).sum()
    };
    let mut t = Topology::default();
    let mut classes: Vec<(u8, u32)> = Vec::new();
    let mut at = 0usize;
    while at + 8 <= buf.len() {
        let rel = u32_at(at);
        let size = u32_at(at + 4) as usize;
        if size < 8 || at + size > buf.len() {
            break;
        }
        let end = at + size;
        match rel {
            0 => {
                t.cores += 1;
                t.logical += masks(at + 32, usize::from(u16_at(at + 30)), end);
                let class = buf.get(at + 9).copied().unwrap_or(0);
                match classes.iter_mut().find(|c| c.0 == class) {
                    Some(c) => c.1 += 1,
                    None => classes.push((class, 1)),
                }
            }
            2 if buf.get(at + 8) == Some(&3) => {
                let kb = u32_at(at + 12) / 1024;
                t.l3.push((kb, masks(at + 40, usize::from(u16_at(at + 38)), end)));
            }
            3 => t.packages += 1,
            _ => {}
        }
        at = end;
    }
    classes.sort_by(|a, b| b.0.cmp(&a.0));
    t.classes = classes;
    t
}

/// [`Edid`] from a display's EDID bytes: the name (descriptor 0xFC) and the range limits (0xFD,
/// with EDID 1.4's +255 flags) of the base block's four descriptors, and AMD's FreeSync vendor
/// block (IEEE OUI 00-00-1A) in a CTA-861 extension's data blocks.
pub fn parse_edid(e: &[u8]) -> Option<Edid> {
    if e.len() < 128 || e[..8] != [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0] {
        return None;
    }
    let mut out = Edid::default();
    for d in [54usize, 72, 90, 108].map(|at| &e[at..at + 18]) {
        if d[0] != 0 || d[1] != 0 {
            continue; // a detailed timing
        }
        match d[3] {
            0xfc => {
                let text: String = d[5..].iter().take_while(|&&b| b != 0x0a && b != 0).map(|&b| b as char).collect();
                let text = text.trim().to_owned();
                if !text.is_empty() {
                    out.name = Some(text);
                }
            }
            0xfd => {
                let lo = u32::from(d[5]) + if d[4] & 1 != 0 { 255 } else { 0 };
                let hi = u32::from(d[6]) + if d[4] & 2 != 0 { 255 } else { 0 };
                if lo > 0 && hi >= lo {
                    out.range = Some((lo, hi));
                }
            }
            _ => {}
        }
    }
    for block in e[128..].chunks_exact(128) {
        if block[0] != 0x02 {
            continue;
        }
        let end = usize::from(block[2]).min(127);
        let mut i = 4usize;
        while i < end {
            let tag = block[i] >> 5;
            let len = usize::from(block[i] & 0x1f);
            if tag == 3 && len >= 3 && block.get(i + 1..i + 4) == Some(&[0x1a, 0x00, 0x00]) {
                out.freesync = true;
            }
            i += 1 + len;
        }
    }
    Some(out)
}

/// The EDID's registry key from a monitor's interface name
/// (`\\?\DISPLAY#GSM5B7F#5&2a1b2c3&0&UID4352#{e6f07b5f-...}`): `DISPLAY\GSM5B7F\5&2a1b2c3&0&UID4352`.
pub fn edid_key(interface: &str) -> Option<String> {
    let rest = interface.strip_prefix(r"\\?\").unwrap_or(interface);
    let mut parts = rest.split('#');
    let (bus, model, instance) = (parts.next()?, parts.next()?, parts.next()?);
    if !bus.eq_ignore_ascii_case("DISPLAY") || model.is_empty() || instance.is_empty() {
        return None;
    }
    Some(format!(r"SYSTEM\CurrentControlSet\Enum\DISPLAY\{model}\{instance}\Device Parameters"))
}

/// `VRROptimizeEnable` from Windows' DirectX settings string (`...;VRROptimizeEnable=1;...`).
pub fn windows_vrr(settings: &str) -> Option<bool> {
    settings.split(';').find_map(|p| match p.trim().split_once('=') {
        Some((k, v)) if k.trim().eq_ignore_ascii_case("VRROptimizeEnable") => Some(v.trim() == "1"),
        _ => None,
    })
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn utf16(s: &[u16]) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

/// A registry value's bytes, of the kinds `flags` allows.
fn reg_bytes(root: windows_sys::Win32::System::Registry::HKEY, key: &str, value: &str, flags: u32) -> Option<Vec<u8>> {
    use windows_sys::Win32::System::Registry::RegGetValueW;
    let (k, v) = (wide(key), wide(value));
    let mut len = 0u32;
    // SAFETY: terminated strings; the first call asks the length only.
    let got = unsafe { RegGetValueW(root, k.as_ptr(), v.as_ptr(), flags, std::ptr::null_mut(), std::ptr::null_mut(), &mut len) };
    if got != 0 || len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    // SAFETY: a buffer of the length given.
    let got = unsafe { RegGetValueW(root, k.as_ptr(), v.as_ptr(), flags, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut len) };
    (got == 0).then(|| {
        buf.truncate(len as usize);
        buf
    })
}

fn reg_string(root: windows_sys::Win32::System::Registry::HKEY, key: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::RRF_RT_REG_SZ;
    let b = reg_bytes(root, key, value, RRF_RT_REG_SZ)?;
    let units: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(utf16(&units).trim().to_owned())
}

fn reg_dword(root: windows_sys::Win32::System::Registry::HKEY, key: &str, value: &str) -> Option<u32> {
    use windows_sys::Win32::System::Registry::RRF_RT_REG_DWORD;
    let b = reg_bytes(root, key, value, RRF_RT_REG_DWORD)?;
    Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?))
}

/// The hardware adapters: the game's card first (by high performance, as the layer picks it; else
/// the most memory of its own), then the others.
fn gpus() -> Vec<Gpu> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
        DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter1, IDXGIAdapter3, IDXGIDevice, IDXGIFactory1, IDXGIFactory6,
    };
    use windows::core::Interface as _;
    let describe = |adapter: &IDXGIAdapter1| -> Option<(Gpu, i64)> {
        // SAFETY: DXGI's own calls on a live adapter.
        unsafe {
            let desc = adapter.GetDesc1().ok()?;
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                return None;
            }
            let name = utf16(&desc.Description).trim().to_owned();
            let own_mb = desc.DedicatedVideoMemory as u64 >> 20;
            let mut g = Gpu {
                integrated: own_mb < 1024 || integrated_by_name(&name),
                name,
                vendor: desc.VendorId,
                own_mb,
                driver: adapter.CheckInterfaceSupport(&IDXGIDevice::IID).ok().map(|v| v as u64),
                ..Gpu::default()
            };
            if let Ok(a3) = adapter.cast::<IDXGIAdapter3>() {
                let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                if a3.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info).is_ok() && info.Budget > 0 {
                    g.budget_mb = Some(info.Budget >> 20);
                }
            }
            let luid = (i64::from(desc.AdapterLuid.HighPart) << 32) | i64::from(desc.AdapterLuid.LowPart);
            Some((g, luid))
        }
    };
    let mut list: Vec<(Gpu, i64)> = Vec::new();
    // SAFETY: DXGI's own calls.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return Vec::new() };
        for i in 0..8 {
            let Ok(adapter) = factory.EnumAdapters1(i) else { break };
            list.extend(describe(&adapter));
        }
        // The layer's choice: the first hardware adapter by high performance.
        let first = factory.cast::<IDXGIFactory6>().ok().and_then(|f6| {
            (0..8).find_map(|i| {
                let a: IDXGIAdapter1 = f6.EnumAdapterByGpuPreference(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE).ok()?;
                describe(&a).map(|g| g.1)
            })
        });
        let at = match first.and_then(|luid| list.iter().position(|g| g.1 == luid)) {
            Some(at) => at,
            None => list.iter().enumerate().max_by_key(|(_, g)| g.0.own_mb).map_or(0, |(i, _)| i),
        };
        if at < list.len() {
            let card = list.remove(at);
            list.insert(0, card);
        }
    }
    list.into_iter().map(|g| g.0).collect()
}

fn power() -> Option<Power> {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut s = SYSTEM_POWER_STATUS { ACLineStatus: 0, BatteryFlag: 0, BatteryLifePercent: 0, SystemStatusFlag: 0, BatteryLifeTime: 0, BatteryFullLifeTime: 0 };
    // SAFETY: one output structure.
    if unsafe { GetSystemPowerStatus(&mut s) } == 0 {
        return None;
    }
    // BatteryFlag 128: no battery; 255: not known.
    Some(Power {
        battery: s.BatteryFlag != 128 && s.BatteryFlag != 255,
        on_mains: match s.ACLineStatus {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        },
        percent: (s.BatteryLifePercent <= 100).then_some(s.BatteryLifePercent),
    })
}

fn topology() -> Option<Topology> {
    use windows_sys::Win32::System::SystemInformation::{GetLogicalProcessorInformationEx, RelationAll};
    let mut len = 0u32;
    // SAFETY: asks the length only.
    unsafe { GetLogicalProcessorInformationEx(RelationAll, std::ptr::null_mut(), &mut len) };
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: an aligned buffer of at least the length given.
    if unsafe { GetLogicalProcessorInformationEx(RelationAll, buf.as_mut_ptr().cast(), &mut len) } == 0 {
        return None;
    }
    // SAFETY: the u64 buffer seen as its bytes, `len` of them written.
    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), (len as usize).min(buf.len() * 8)) };
    let t = parse_topology(bytes);
    (t.cores > 0).then_some(t)
}

fn memory() -> (u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data.
    let mut s: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    s.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: the structure's length set.
    if unsafe { GlobalMemoryStatusEx(&mut s) } == 0 {
        return (0, 0);
    }
    (s.ullTotalPhys >> 20, s.ullAvailPhys >> 20)
}

fn display() -> Option<Display> {
    use windows_sys::Win32::Graphics::Gdi::{
        DEVMODEW, DISPLAY_DEVICE_PRIMARY_DEVICE, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplaySettingsW,
    };
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_BINARY};
    use windows_sys::Win32::UI::WindowsAndMessaging::EDD_GET_DEVICE_INTERFACE_NAME;
    // SAFETY: plain data, its size set.
    let mut mode: DEVMODEW = unsafe { std::mem::zeroed() };
    mode.dmSize = size_of::<DEVMODEW>() as u16;
    // SAFETY: the primary display's current mode into `mode`.
    if unsafe { EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut mode) } == 0 {
        return None;
    }
    let mut d = Display { width: mode.dmPelsWidth, height: mode.dmPelsHeight, hz: mode.dmDisplayFrequency, ..Display::default() };
    let new_device = || {
        // SAFETY: plain data, its size set.
        let mut dev: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
        dev.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        dev
    };
    // The primary adapter output, then its first monitor's interface name.
    let mut adapter = new_device();
    let primary = (0..16).find_map(|i| {
        // SAFETY: an output structure with its size set.
        let ok = unsafe { EnumDisplayDevicesW(std::ptr::null(), i, &mut adapter, 0) } != 0;
        (ok && adapter.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0).then(|| adapter.DeviceName)
    });
    if let Some(name) = primary {
        let mut monitor = new_device();
        // SAFETY: the adapter's terminated name; an output structure with its size set.
        if unsafe { EnumDisplayDevicesW(name.as_ptr(), 0, &mut monitor, EDD_GET_DEVICE_INTERFACE_NAME) } != 0
            && let Some(key) = edid_key(&utf16(&monitor.DeviceID))
        {
            d.edid = reg_bytes(HKEY_LOCAL_MACHINE, &key, "EDID", RRF_RT_REG_BINARY).and_then(|b| parse_edid(&b));
        }
    }
    d.windows_vrr = reg_string(HKEY_CURRENT_USER, r"Software\Microsoft\DirectX\UserGpuPreferences", "DirectXUserGlobalSettings")
        .and_then(|s| windows_vrr(&s));
    Some(d)
}

/// Reads the PC. Asks Windows only (no program is started); about a tenth of a second.
pub fn scan() -> Scan {
    use windows_sys::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    let mut gpus = gpus().into_iter();
    let card = gpus.next();
    let (ram_mb, ram_free_mb) = memory();
    Scan {
        card,
        others: gpus.collect(),
        power: power(),
        cpu: reg_string(HKEY_LOCAL_MACHINE, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString"),
        topology: topology(),
        ram_mb,
        ram_free_mb,
        display: display(),
        hags: reg_dword(HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers", "HwSchMode").map(|v| v == 2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtx_series_from_names() {
        assert_eq!(rtx_series("NVIDIA GeForce RTX 5080"), Some(50));
        assert_eq!(rtx_series("NVIDIA GeForce RTX 5050 Laptop GPU"), Some(50));
        assert_eq!(rtx_series("NVIDIA GeForce RTX 4070 Ti"), Some(40));
        assert_eq!(rtx_series("NVIDIA GeForce RTX 3070 Laptop GPU"), Some(30));
        assert_eq!(rtx_series("NVIDIA RTX 3000 Ada Generation Laptop GPU"), Some(40));
        assert_eq!(rtx_series("NVIDIA RTX PRO 6000 Blackwell Workstation Edition"), Some(50));
        assert_eq!(rtx_series("NVIDIA RTX A4000"), None);
        assert_eq!(rtx_series("NVIDIA GeForce GTX 1660 SUPER"), None);
        assert_eq!(rtx_series("AMD Radeon RX 7800 XT"), None);
    }

    #[test]
    fn integrated_gpus_by_name() {
        assert!(integrated_by_name("Intel(R) UHD Graphics 770"));
        assert!(integrated_by_name("Intel(R) Iris(R) Xe Graphics"));
        assert!(!integrated_by_name("Intel(R) Arc(TM) A770 Graphics"));
        assert!(integrated_by_name("AMD Radeon(TM) Graphics"));
        assert!(integrated_by_name("AMD Radeon(TM) 780M"));
        assert!(integrated_by_name("AMD Radeon(TM) Vega 8 Graphics"));
        assert!(!integrated_by_name("AMD Radeon RX 7900 XTX"));
        assert!(!integrated_by_name("NVIDIA GeForce RTX 5080"));
    }

    /// A `PROCESSOR_RELATIONSHIP` record (48 bytes: one group mask).
    fn core(class: u8, mask: u64) -> Vec<u8> {
        let mut r = vec![0u8; 48];
        r[4..8].copy_from_slice(&48u32.to_le_bytes());
        r[9] = class;
        r[30..32].copy_from_slice(&1u16.to_le_bytes());
        r[32..40].copy_from_slice(&mask.to_le_bytes());
        r
    }

    /// A `CACHE_RELATIONSHIP` record (56 bytes: one group mask).
    fn cache(level: u8, kb: u32, mask: u64) -> Vec<u8> {
        let mut r = vec![0u8; 56];
        r[0..4].copy_from_slice(&2u32.to_le_bytes());
        r[4..8].copy_from_slice(&56u32.to_le_bytes());
        r[8] = level;
        r[12..16].copy_from_slice(&(kb * 1024).to_le_bytes());
        r[38..40].copy_from_slice(&1u16.to_le_bytes());
        r[40..48].copy_from_slice(&mask.to_le_bytes());
        r
    }

    #[test]
    fn topology_of_a_hybrid_intel() {
        // 2 performance cores with two threads each, 4 efficient cores, one L3.
        let mut buf = Vec::new();
        buf.extend(core(1, 0b11));
        buf.extend(core(1, 0b1100));
        for i in 4..8 {
            buf.extend(core(0, 1 << i));
        }
        buf.extend(cache(2, 1280, 0b11));
        buf.extend(cache(3, 24 * 1024, 0xff));
        let t = parse_topology(&buf);
        assert_eq!((t.cores, t.logical), (6, 8));
        assert!(t.hybrid());
        assert_eq!(t.classes, vec![(1, 2), (0, 4)]);
        assert_eq!(t.l3, vec![(24 * 1024, 8)]);
        assert!(!t.uneven_l3());
    }

    #[test]
    fn topology_of_a_dual_ccd_x3d() {
        let mut buf = Vec::new();
        for i in 0..16 {
            buf.extend(core(0, 0b11 << (2 * i)));
        }
        buf.extend(cache(3, 96 * 1024, 0xffff));
        buf.extend(cache(3, 32 * 1024, 0xffff_0000));
        let t = parse_topology(&buf);
        assert_eq!((t.cores, t.logical), (16, 32));
        assert!(!t.hybrid());
        assert!(t.uneven_l3());
        // A cut record ends the walk without a panic.
        let t = parse_topology(&buf[..buf.len() - 10]);
        assert_eq!(t.l3.len(), 1);
    }

    fn edid_with(descriptors: &[[u8; 18]], extension: Option<Vec<u8>>) -> Vec<u8> {
        let mut e = vec![0u8; 128];
        e[..8].copy_from_slice(&[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]);
        for (i, d) in descriptors.iter().enumerate() {
            e[54 + 18 * i..72 + 18 * i].copy_from_slice(d);
        }
        if let Some(x) = extension {
            e.extend(x);
        }
        e
    }

    #[test]
    fn edid_name_range_and_freesync() {
        let mut name = [0u8; 18];
        name[3] = 0xfc;
        name[5..12].copy_from_slice(b"M27Q\n  ");
        let mut range = [0u8; 18];
        range[3] = 0xfd;
        range[5] = 48;
        range[6] = 170;
        // A CTA extension: an AMD vendor block (OUI 00-00-1A, 8 bytes) at 4, DTDs at 13.
        let mut cta = vec![0u8; 128];
        cta[0] = 0x02;
        cta[2] = 13;
        cta[4] = (3 << 5) | 8;
        cta[5..8].copy_from_slice(&[0x1a, 0x00, 0x00]);
        let e = parse_edid(&edid_with(&[name, range], Some(cta))).unwrap();
        assert_eq!(e.name.as_deref(), Some("M27Q"));
        assert_eq!(e.range, Some((48, 170)));
        assert!(e.freesync);
        // EDID 1.4's +255 on the maximum: 48-360 Hz.
        let mut fast = range;
        fast[4] = 2;
        fast[6] = 105;
        assert_eq!(parse_edid(&edid_with(&[fast], None)).unwrap().range, Some((48, 360)));
        assert!(!parse_edid(&edid_with(&[], None)).unwrap().freesync);
        assert_eq!(parse_edid(&[0u8; 128]), None);
    }

    #[test]
    fn edid_keys_and_windows_vrr() {
        assert_eq!(
            edid_key(r"\\?\DISPLAY#GSM5B7F#5&2a1b2c3&0&UID4352#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}").as_deref(),
            Some(r"SYSTEM\CurrentControlSet\Enum\DISPLAY\GSM5B7F\5&2a1b2c3&0&UID4352\Device Parameters")
        );
        assert_eq!(edid_key(r"MONITOR\Default_Monitor"), None);
        assert_eq!(windows_vrr("SwapEffectUpgradeEnable=1;VRROptimizeEnable=1;"), Some(true));
        assert_eq!(windows_vrr("VRROptimizeEnable=0;"), Some(false));
        assert_eq!(windows_vrr("SwapEffectUpgradeEnable=1;"), None);
    }

    /// The scan of the PC the tests run on, printed (`cargo test -p larp -- --ignored scan_this_pc --nocapture`).
    #[test]
    #[ignore]
    fn scan_this_pc() {
        let s = scan();
        for l in s.lines() {
            println!("{l}");
        }
        assert!(s.card.is_some() && s.ram_mb > 0);
    }

    #[test]
    fn laptop_signs() {
        let card = |name: &str| Some(Gpu { name: name.into(), vendor: NVIDIA, own_mb: 8000, ..Gpu::default() });
        let mut s = Scan { card: card("NVIDIA GeForce RTX 5050 Laptop GPU"), ..Scan::default() };
        assert!(s.laptop().is_some());
        s.card = card("NVIDIA GeForce RTX 5080");
        assert!(s.laptop().is_none());
        // A battery alone may be a UPS; with a GPU in the processor beside it, a laptop.
        s.power = Some(Power { battery: true, on_mains: Some(false), percent: Some(50) });
        assert!(s.laptop().is_none());
        assert!(s.on_battery());
        s.others.push(Gpu { name: "Intel(R) UHD Graphics".into(), vendor: INTEL, own_mb: 128, integrated: true, ..Gpu::default() });
        assert!(s.laptop().is_some());
        assert!(s.lines().iter().all(|l| l.starts_with("PC scan: ")));
    }
}
