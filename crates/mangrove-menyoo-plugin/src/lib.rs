//! Mangrove's plugin for Menyoo DX12 (joeplenty's mod menu): "Story characters". Lucia or Jason
//! plays as any of the 312 story characters, or as the other lead, or as themselves again: the
//! lists, groups and names of the Protagonist Swap mod's F5 menu (retired), and each row does
//! what a row of that menu did, through the swap engine built into the game's program
//! (`larp_protagonist_swap::api`).
//!
//! Menyoo loads every 64-bit DLL of `menyooStuff\plugins\`; the launcher copies this one there
//! when Menyoo is installed and at every start when it changed. In Menyoo: Main Menu, Plugins,
//! Story characters, then "Lucia plays as ...", "Jason plays as ..." (each with "Back to herself"
//! / "Back to himself" and the groups of the F5 picker: Main cast, Women or Men, Others, the
//! other kind marked experimental) and "Back to themselves" (both leads).
//!
//! How it reaches the engine: the game's program sets `MANGROVE_SWAP_TABLE` (the address of the
//! engine's function table, `0x...`) in its own environment before it loads Menyoo; this plugin
//! reads it when Menyoo starts it, checks that the address lies in the game's program (the
//! process's main module) and that the table begins with the engine's magic, a version it knows
//! and a size at least its own ([`Engine::at`]), and calls nothing otherwise. The character data
//! comes from the engine's table, which reads roster.rs: nothing is listed here.
//!
//! A second submenu, "Mods", has a switch per mod: the built-in ones (Money menu, First person,
//! PC key icons, the Protagonist Swap engine, Menyoo DX12) and each mod of the Mangrove folder's
//! `mods\`, each showing whether it is on. It calls the game's own store (the one the launcher's
//! Mods page uses) through the game's second table, `MANGROVE_MODS_TABLE`
//! (`mangrove_mods_api::ModsTable`), checked as the swap table is ([`Mods::at`]). A row that is
//! live says so in its label; any other change counts at the next start, and the toast says so.
//!
//! Built against Menyoo DX12's plugin SDK (MIT, vendored in `third-party/menyoo-plugin-sdk`).
//! GPL-3.0-or-later, as the swap engine it drives (Sweet-Victory's Protagonist Swap mod).

use std::ffi::{CStr, c_char};

use larp_protagonist_swap::api::{self, SwapTable};
use mangrove_mods_api::{self as mods_api, ModsTable};
use menyoo_plugin_sdk::{MenuHandle, PluginContext, define_menyoo_plugin};

/// The submenu's title in Menyoo's Plugins menu.
pub const TITLE: &str = "Story characters";
const DESCRIPTION: &str = "Lucia or Jason plays as any story character (Mangrove's Protagonist Swap engine)";
pub const LEADS: [&str; 2] = ["Lucia", "Jason"];
const BACK: [&str; 2] = ["Back to herself", "Back to himself"];
/// The groups in the order the F5 picker had them (the lead's own place is "Back to ...").
const GROUPS: [u32; 4] = [api::GROUP_MAIN, api::GROUP_SAME, api::GROUP_UNKNOWN, api::GROUP_OTHER];

/// The engine's table in the game's program.
#[derive(Clone, Copy)]
pub struct Engine(&'static SwapTable);

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Engine({:#x})", self.address())
    }
}

fn text(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: the engine's strings are NUL-ended and kept for the process's life.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// Whether `addr` lies in the process's main module (the game's program).
fn in_main_module(addr: usize) -> bool {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW, GetModuleHandleW,
    };
    let mut module = std::ptr::null_mut();
    // SAFETY: with FROM_ADDRESS the name is an address, only looked up; nothing is read there.
    let found = unsafe {
        GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, addr as *const u16, &mut module)
    } != 0;
    // SAFETY: no name: the main module's handle.
    found && !module.is_null() && module == unsafe { GetModuleHandleW(std::ptr::null()) }
}

/// The table of type `T` at `addr`, if it is aligned and lies whole in the game's program.
fn in_program<T>(addr: usize) -> Result<&'static T, String> {
    let size = std::mem::size_of::<T>();
    if addr == 0 || addr % std::mem::align_of::<T>() != 0 {
        return Err(format!("{addr:#x} is not a table's address"));
    }
    if !in_main_module(addr) || !in_main_module(addr + size - 1) {
        return Err(format!("{addr:#x} is not in the game's program"));
    }
    // SAFETY: the whole table's span lies in the main module's image, which stays mapped.
    Ok(unsafe { &*(addr as *const T) })
}

/// The address an environment variable holds (`0x` and hex).
fn address_in(var: &str) -> Result<usize, String> {
    let v = std::env::var(var).map_err(|_| format!("{var} is not set: this is not Mangrove's game program"))?;
    let hex = v.trim().trim_start_matches("0x").trim_start_matches("0X");
    usize::from_str_radix(hex, 16).map_err(|_| format!("{var}={v} is not an address"))
}

impl Engine {
    /// The table at `addr`, if it lies whole in the game's program and is the engine's, of a
    /// version this plugin knows.
    pub fn at(addr: usize) -> Result<Engine, String> {
        let size = std::mem::size_of::<SwapTable>();
        let t: &'static SwapTable = in_program(addr)?;
        if t.magic != api::MAGIC {
            return Err(format!("no swap table at {addr:#x}"));
        }
        if t.version < api::VERSION || (t.size as usize) < size {
            return Err(format!("a swap table of another version ({}, {} bytes)", t.version, t.size));
        }
        Ok(Engine(t))
    }

    /// The table `MANGROVE_SWAP_TABLE` names.
    pub fn find() -> Result<Engine, String> {
        Engine::at(address_in(api::ENV)?)
    }

    pub fn address(self) -> usize {
        self.0 as *const SwapTable as usize
    }
    pub fn running(self) -> bool {
        (self.0.running)() != 0
    }
    pub fn count(self, lead: u32) -> u32 {
        (self.0.count)(lead)
    }
    pub fn id(self, lead: u32, index: u32) -> String {
        text((self.0.id)(lead, index))
    }
    pub fn name(self, lead: u32, index: u32) -> String {
        text((self.0.name)(lead, index))
    }
    pub fn group(self, lead: u32, index: u32) -> u32 {
        (self.0.group)(lead, index)
    }
    pub fn group_name(self, lead: u32, group: u32) -> String {
        text((self.0.group_name)(lead, group))
    }
    pub fn other_kind(self, lead: u32, index: u32) -> bool {
        (self.0.other_kind)(lead, index) != 0
    }
    pub fn choose(self, lead: u32, index: u32) -> i32 {
        (self.0.choose)(lead, index)
    }
}

/// A row: who a lead plays as when it is picked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub lead: u32,
    /// The place in the lead's list (0: themselves).
    pub index: u32,
    pub id: String,
    pub label: String,
    pub help: String,
}

#[derive(Clone, Debug)]
pub struct Group {
    pub name: String,
    pub rows: Vec<Row>,
}

/// One lead's submenu: "Back to herself", then the groups.
#[derive(Clone, Debug)]
pub struct Lead {
    pub lead: u32,
    pub title: String,
    pub back: Row,
    pub groups: Vec<Group>,
}

/// What the submenu lists, from the engine's table: for each lead, themselves, then every other
/// place of their list under its group, in the list's order.
pub fn plan(e: Engine) -> Vec<Lead> {
    (0..2u32)
        .map(|lead| {
            let who = LEADS[lead as usize];
            let n = e.count(lead);
            let back = Row {
                lead,
                index: 0,
                id: e.id(lead, 0),
                label: BACK[lead as usize].to_owned(),
                help: format!("{who} as the game has {}", ["her", "him"][lead as usize]),
            };
            let groups = GROUPS
                .iter()
                .filter_map(|&g| {
                    let rows: Vec<Row> = (1..n)
                        .filter(|&i| e.group(lead, i) == g)
                        .map(|i| {
                            let name = e.name(lead, i);
                            let mut help = format!("{who} plays as {name}, everywhere in the game");
                            if e.other_kind(lead, i) {
                                help.push_str(&format!(". Experimental: {}'s own skeleton wears the look", who));
                            }
                            Row { lead, index: i, id: e.id(lead, i), label: name, help }
                        })
                        .collect();
                    (!rows.is_empty()).then(|| Group { name: e.group_name(lead, g), rows })
                })
                .collect();
            Lead { lead, title: format!("{who} plays as ..."), back, groups }
        })
        .collect()
}

/// The toast after a row: what was done, or why nothing was.
fn said(rc: i32, row: &Row) -> (String, String) {
    let who = LEADS[row.lead as usize];
    match rc {
        api::DONE if row.index == 0 => (format!("{who} is {} again", ["herself", "himself"][row.lead as usize]), "Saved for the next start too.".to_owned()),
        api::DONE => (format!("{who} plays as {}", row.label), "Saved for the next start too.".to_owned()),
        api::NOT_RUNNING => (
            "Not available".to_owned(),
            "Mangrove's swap engine is off: LARP_PROTAGONIST_SWAP=0 in options.ini's switches, or a game version it doesn't know (protagonist-swap.log says which).".to_owned(),
        ),
        _ => ("Not available".to_owned(), format!("{} is not in {who}'s list.", row.label)),
    }
}

fn add(ctx: PluginContext, menu: MenuHandle, e: Engine, row: &Row, label: &str) {
    let row_for_click = row.clone();
    menu.on_action(label, &row.help, move || {
        let rc = e.choose(row_for_click.lead, row_for_click.index);
        let (what, more) = said(rc, &row_for_click);
        ctx.notify(TITLE, &what, &more);
    });
}

/// Registers the leads' submenus and the rows in `menu`; returns how many character rows (the
/// "Back to ..." ones left out). A host without child submenus (SDK v1) gets one flat list.
pub fn build(ctx: PluginContext, menu: MenuHandle, e: Engine) -> usize {
    let mut rows = 0;
    for l in plan(e) {
        let who = LEADS[l.lead as usize];
        let sub = menu.register_child_submenu(&l.title, &format!("Who {who} looks like, everywhere in the game"));
        let flat = |label: &str| if sub.is_some() { label.to_owned() } else { format!("{who}: {label}") };
        let target = sub.unwrap_or(menu);
        add(ctx, target, e, &l.back, &flat(&l.back.label));
        for g in &l.groups {
            let group_menu = sub.and_then(|s| s.register_child_submenu(&g.name, &format!("{} characters", g.rows.len())));
            for r in &g.rows {
                add(ctx, group_menu.unwrap_or(target), e, r, &flat(&r.label));
                rows += 1;
            }
        }
    }
    menu.on_action("Back to themselves", "Lucia and Jason as the game has them", move || {
        let rcs = [e.choose(0, 0), e.choose(1, 0)];
        let (what, more) = if rcs.iter().all(|&rc| rc == api::DONE) {
            ("Lucia and Jason are themselves again".to_owned(), "Saved for the next start too.".to_owned())
        } else {
            said(rcs.into_iter().find(|&rc| rc != api::DONE).unwrap_or(api::BAD_ARG), &Row { lead: 0, index: 0, id: String::new(), label: String::new(), help: String::new() })
        };
        ctx.notify(TITLE, &what, &more);
    });
    rows
}

// ------------------------------------------------------------------ the Mods submenu

/// The Mods submenu's title in Menyoo's Plugins menu.
pub const MODS_TITLE: &str = "Mods";
const MODS_DESCRIPTION: &str = "Turn Mangrove's mods on or off: the built-in ones and the mods folder's (the launcher's Mods page has the same switches)";

/// The game's table of mod switches.
#[derive(Clone, Copy)]
pub struct Mods(&'static ModsTable);

impl std::fmt::Debug for Mods {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Mods({:#x})", self.address())
    }
}

impl Mods {
    /// The table at `addr`, if it lies whole in the game's program and is the mod switches', of a
    /// version this plugin knows.
    pub fn at(addr: usize) -> Result<Mods, String> {
        let t: &'static ModsTable = in_program(addr)?;
        if t.magic != mods_api::MAGIC {
            return Err(format!("no mods table at {addr:#x}"));
        }
        if t.version < mods_api::VERSION || (t.size as usize) < std::mem::size_of::<ModsTable>() {
            return Err(format!("a mods table of another version ({}, {} bytes)", t.version, t.size));
        }
        Ok(Mods(t))
    }

    /// The table `MANGROVE_MODS_TABLE` names.
    pub fn find() -> Result<Mods, String> {
        Mods::at(address_in(mods_api::ENV)?)
    }

    pub fn address(self) -> usize {
        self.0 as *const ModsTable as usize
    }
    pub fn count(self) -> u32 {
        (self.0.count)()
    }
    pub fn id(self, i: u32) -> String {
        text((self.0.id)(i))
    }
    pub fn name(self, i: u32) -> String {
        text((self.0.name)(i))
    }
    pub fn description(self, i: u32) -> String {
        text((self.0.description)(i))
    }
    pub fn is_on(self, i: u32) -> bool {
        (self.0.is_on)(i) == 1
    }
    pub fn live(self, i: u32) -> bool {
        (self.0.live)(i) != 0
    }
    pub fn set_on(self, i: u32, on: bool) -> i32 {
        (self.0.set_on)(i, i32::from(on))
    }
}

/// A switch of the Mods submenu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModRow {
    pub index: u32,
    pub id: String,
    pub name: String,
    /// The row's label: the name, "(live)" after it when a change takes effect now.
    pub label: String,
    pub help: String,
    pub on: bool,
    pub live: bool,
}

/// The switches, from the game's table, in its order.
pub fn mod_rows(m: Mods) -> Vec<ModRow> {
    (0..m.count())
        .map(|i| {
            let (name, live) = (m.name(i), m.live(i));
            ModRow { index: i, id: m.id(i), label: if live { format!("{name} (live)") } else { name.clone() }, name, help: m.description(i), on: m.is_on(i), live }
        })
        .collect()
}

/// The toast after a switch: what was done and when it counts, or why nothing was.
pub fn mod_said(rc: i32, row: &ModRow, on: bool) -> (String, String) {
    let state = format!("{} {}", row.name, if on { "on" } else { "off" });
    match rc {
        mods_api::NOW => (state, "Now. Saved for the next start too.".to_owned()),
        mods_api::NEXT_START => (state, "Takes effect at the next start of the game (a loaded mod stays loaded until then).".to_owned()),
        mods_api::NOT_SAVED => ("Not changed".to_owned(), "Mangrove's options.ini could not be written; the game's log says why.".to_owned()),
        _ => ("Not changed".to_owned(), format!("{} is not in the game's list.", row.name)),
    }
}

/// Registers a switch per mod in `menu`; returns how many. An empty list gets one row that says
/// where mods go.
pub fn build_mods(ctx: PluginContext, menu: MenuHandle, m: Mods) -> usize {
    let rows = mod_rows(m);
    if rows.is_empty() {
        menu.on_action("No mods", "Drop .dll or .asi mods in the Mangrove folder's mods folder; they show here at the next start.", move || {
            ctx.notify(MODS_TITLE, "No mods", "Drop .dll or .asi mods in the Mangrove folder's mods folder.");
        });
        return 0;
    }
    for r in &rows {
        let row = r.clone();
        menu.on_toggle(&r.label, &r.help, r.on, move |on| {
            let rc = m.set_on(row.index, on);
            let (what, more) = mod_said(rc, &row, on);
            ctx.notify(MODS_TITLE, &what, &more);
        });
    }
    rows.len()
}

fn on_mods_init(ctx: PluginContext) {
    let Some(menu) = ctx.register_submenu(MODS_TITLE, MODS_DESCRIPTION) else {
        ctx.log_warn("Mods: Menyoo did not make the submenu");
        return;
    };
    match Mods::find() {
        Ok(m) => {
            let n = build_mods(ctx, menu, m);
            ctx.log_info(&format!("Mods: {n} switches; mods table at {:#x}", m.address()));
        }
        Err(why) => {
            ctx.log_warn(&format!("Mods: {why}; the submenu says it is not available"));
            menu.on_action("Not available here", &why, move || {
                ctx.notify(MODS_TITLE, "Not available", "Mods works in Mangrove's game program only.");
            });
        }
    }
}

fn on_init(ctx: PluginContext) -> Result<(), String> {
    let menu = ctx.register_submenu(TITLE, DESCRIPTION).ok_or_else(|| "Menyoo did not make the submenu".to_owned())?;
    match Engine::find() {
        Ok(e) => {
            let n = build(ctx, menu, e);
            ctx.log_info(&format!(
                "Story characters: {n} character rows for Lucia and Jason; swap table at {:#x}; engine {}",
                e.address(),
                if e.running() { "running" } else { "not running yet (picks answer once its hooks are placed)" }
            ));
        }
        Err(why) => {
            ctx.log_warn(&format!("Story characters: {why}; the submenu says it is not available"));
            menu.on_action("Not available here", &why, move || {
                ctx.notify(TITLE, "Not available", "Story characters works in Mangrove's game program only.");
            });
        }
    }
    // beside Story characters in Plugins
    on_mods_init(ctx);
    Ok(())
}

define_menyoo_plugin! {
    name: "Story characters",
    version: "1.0.0",
    author: "Mangrove (engine and roster: Protagonist Swap by Sweet-Victory)",
    description: "Lucia or Jason plays as any of the 312 story characters, through Mangrove's Protagonist Swap engine; Mods: Mangrove's mods on or off",
    init: on_init,
}

#[cfg(test)]
mod tests;
