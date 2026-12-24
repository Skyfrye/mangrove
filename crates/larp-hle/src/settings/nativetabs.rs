//! F10's pages as native tabs of the title's own Pause -> Settings screen
//! (`LARP_NATIVE_PC_TABS`, on unless `0`): PICTURE and UNTESTED, a row for
//! every option F10 shows on its Picture and Untested pages
//! (`super::menu_options`), and KEYS, a row for every mouse and keyboard
//! setting of F10's Keys page (while mouse and keyboard is on; the key
//! bindings stay in F10, where a key is caught by pressing it). The tabs
//! follow the title's display tab and the layer's graphics tab
//! (`titlemenu`).
//!
//! A row changes its option the way F10 does: `super::set_option`, the
//! settings' own change (the file written, then the value given at once,
//! at the title's frame reset or at the next start, as F10 says), or
//! `keytab::set`, the bindings' own change, for a mouse and keyboard
//! setting. Rows read their values back from the same state at every
//! change from either side ([`changed`]), so F10 and the tabs agree. A row
//! has F10's name, its description and its line on when a change takes
//! effect. An option whose choices are off and on is a toggle: switched to
//! the value its default runs with, it goes back to default (F10's first
//! pick, the title's own or the launcher's choice for this PC); every
//! other option is a slider over F10's picks, default first.
//!
//! Ported from Expanded-Native-Menu by ilnnil (MIT; licence text:
//! `licenses/EXPANDED-NATIVE-MENU-MIT.txt`), commit 79aec47: its native
//! layer for build 1.0.2.1, each address and offset checked against the
//! title. The screen's tab builder and row builder (`settings_menu`'s
//! `fill_tabs`, `add_category` and `fill_rows`), its sections, the title's
//! toggle (widget 0x21FD55A2, 0x58 bytes) and slider (0xE87016BD, 0x80
//! bytes) rows as Rust objects whose vtables hold the title's own methods
//! and ours, the data binding's pushes, the screen's refresh after a
//! change (`screen_update`), and a text table the title's text lookup
//! (`text_lookup`) is sent to. Added here: the screen's Restore default (X)
//! and Restore all (Y) put a tab's rows back to default the way F10's
//! reset does ([`restore_begin`]); the title's own restore is made for its
//! field rows and would hand a toggle row to its built-in toggle's setter
//! (an unrelated game setting written) and a slider row's missing field
//! binding to its field restore. Not taken: its settings model, its graphics
//! preset and engine keys, and its live button-prompt switch (the PC key
//! icons are a mouse and keyboard setting here). Its text keys moved from
//! 0xBEBE0xxx, where two of the title's dialogue lines are (0xBEBE07FA,
//! 0xBEBE0BE5), to [`TEXT_BASE`].

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::mem::offset_of;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use larp_game::settings::{Page, SETTINGS};

use super::gfxtab::joaat;
use super::keytab;
use crate::modules::gameinput::mnk::{self, SettingInfo};

/// Whether the Settings screen gets the tabs (`LARP_NATIVE_PC_TABS`, on
/// unless `0`); off, the screen is as the title (and the graphics tab) make it.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_NATIVE_PC_TABS").map_or(true, |v| v.trim() != "0"))
}

// ---------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------

/// The tabs' text keys: `TEXT_BASE | slot`, the slot's [`GEN_BIT`] flipped
/// at each change so the screen asks for the text again. joaat of
/// "larp_native_menu" with its low 12 bits cleared; no text table of the
/// title's has a key from 0x5D38B000 to 0x5D38BFFF (every table in data,
/// packs, script and textures .rpf read, 2026-12-21).
const TEXT_BASE: u32 = 0x5D38_B000;
const TEXT_MASK: u32 = 0xFFFF_F000;
const GEN_BIT: u32 = 0x0800;
const SLOT_MASK: u32 = 0x07FF;

/// Buffers per slot: a reader keeps the one it was given while the next is written.
const TEXT_RINGS: usize = 4;
/// Bytes per text, the closing NUL among them.
const TEXT_CAP: usize = 768;

struct TextSlot {
    active: AtomicU8,
    bufs: UnsafeCell<[[u8; TEXT_CAP]; TEXT_RINGS]>,
}

struct Texts {
    slots: Box<[TextSlot]>,
    write: Mutex<()>,
}

// SAFETY: a reader reads `bufs[active]` after an Acquire load; writers take
// `write` and write only `bufs[(active + 1) % TEXT_RINGS]` before a Release store.
unsafe impl Sync for Texts {}

impl Texts {
    fn new(slots: usize) -> Self {
        let slots = (0..slots)
            .map(|_| TextSlot {
                active: AtomicU8::new(0),
                bufs: UnsafeCell::new([[0; TEXT_CAP]; TEXT_RINGS]),
            })
            .collect();
        Self {
            slots,
            write: Mutex::new(()),
        }
    }

    fn set(&self, slot: u32, text: &str) {
        let Some(s) = self.slots.get((slot & SLOT_MASK) as usize) else { return };
        let _guard = self.write.lock().unwrap_or_else(|e| e.into_inner());
        let next = (s.active.load(Ordering::Relaxed) as usize + 1) % TEXT_RINGS;
        let clean: String = text.chars().filter(|&c| c != '\0').collect();
        let mut end = clean.len().min(TEXT_CAP - 1);
        while !clean.is_char_boundary(end) {
            end -= 1;
        }
        // SAFETY: writers are serialised by `write`; `next` is not the buffer readers are given.
        unsafe {
            let dst = &mut (*s.bufs.get())[next];
            dst[..end].copy_from_slice(&clean.as_bytes()[..end]);
            dst[end] = 0;
        }
        s.active.store(next as u8, Ordering::Release);
    }

    fn ptr(&self, slot: u32) -> Option<*const u8> {
        let s = self.slots.get((slot & SLOT_MASK) as usize)?;
        let ring = s.active.load(Ordering::Acquire) as usize;
        // SAFETY: `ring < TEXT_RINGS`; every buffer ends in a NUL.
        Some(unsafe { (*s.bufs.get())[ring].as_ptr() })
    }
}

/// The text for key `hash` when it is one of the tabs': the title's text
/// lookup (`text_lookup(context, hash, flag)`) returns it in place of its own.
pub fn text(hash: u32) -> Option<*const u8> {
    if hash & TEXT_MASK != TEXT_BASE {
        return None;
    }
    let p = PLAN.get()?.texts.ptr(hash)?;
    static SERVED: AtomicBool = AtomicBool::new(false);
    if !SERVED.swap(true, Ordering::Relaxed) {
        println!("settings       native tabs: the title's text lookup is given our text (key {hash:#010x})");
    }
    Some(p)
}

// ---------------------------------------------------------------------------
// The tabs and their rows
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    /// One of F10's options pages.
    Page(Page),
    /// F10's Keys page: the mouse and keyboard's settings.
    Keys,
}

struct Tab {
    /// The rows' category key (no row of the title's names it).
    category: u32,
    /// joaat of the tab's name.
    id: u32,
    name: &'static str,
    /// Its one section's heading.
    section: &'static str,
    source: Source,
}

const TABS: [Tab; 3] = [
    Tab {
        category: joaat("larp_native_tab_picture"),
        id: joaat("larp_native_picture"),
        name: "PICTURE",
        section: "Read in the title's code",
        source: Source::Page(Page::Picture),
    },
    Tab {
        category: joaat("larp_native_tab_untested"),
        id: joaat("larp_native_untested"),
        name: "UNTESTED",
        section: "Read by the title; their effect on this host is not known",
        source: Source::Page(Page::Untested),
    },
    Tab {
        category: joaat("larp_native_tab_keys"),
        id: joaat("larp_native_keys"),
        name: "KEYS",
        section: "Mouse and keyboard",
        source: Source::Keys,
    },
];

/// The layout the title's tabs other than controls and account have (joaat
/// "DEFAULT"... as `settings_menu_build_categories` passes it).
pub const TAB_STYLE: u32 = 0xE4DF_46D5;

/// A tab's text slot, and its section heading's.
const fn tab_slot(t: usize) -> u32 {
    1 + t as u32
}
const fn section_slot(t: usize) -> u32 {
    4 + t as u32
}
/// The first row's text slot.
const FIRST_ROW_SLOT: u32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum What {
    /// An option of F10's, by index into [`SETTINGS`].
    Option(usize),
    /// A mouse and keyboard setting, by its name in the bindings file.
    Key(&'static str),
}

struct Row {
    what: What,
    toggle: bool,
    /// Its slider's values (toggles: 2).
    count: usize,
    label: u32,
    about: u32,
}

struct Plan {
    rows: Vec<Row>,
    tab_rows: [Vec<usize>; 3],
    /// Each row's value as the slider or toggle shows it ([`refresh`]).
    current: Box<[AtomicI32]>,
    /// Each row's value differs from its default.
    modified: Box<[AtomicBool]>,
    texts: Texts,
}

/// A mouse and keyboard setting with values `0` and `1` is a toggle.
fn key_toggle(s: &SettingInfo) -> bool {
    s.choices.len() == 2 && s.choices.iter().all(|(v, _)| *v == "0" || *v == "1") && s.choices[0].0 != s.choices[1].0
}

fn make_plan(keys: &[SettingInfo]) -> Plan {
    let mut rows = Vec::new();
    let mut tab_rows: [Vec<usize>; 3] = Default::default();
    let mut slot = FIRST_ROW_SLOT;
    let mut push = |rows: &mut Vec<Row>, what: What, tab: usize, toggle: bool, count: usize| {
        tab_rows[tab].push(rows.len());
        rows.push(Row {
            what,
            toggle,
            count,
            label: slot,
            about: slot + 1,
        });
        slot += 2;
    };
    for (t, tab) in TABS.iter().enumerate() {
        match tab.source {
            Source::Page(page) => {
                for i in super::menu_options(page) {
                    let def = &SETTINGS[i];
                    let toggle = super::is_switch(def);
                    push(&mut rows, What::Option(i), t, toggle, if toggle { 2 } else { def.choices.len() + 1 });
                }
            }
            Source::Keys => {
                for s in keys {
                    let toggle = key_toggle(s);
                    let count = if toggle { 2 } else { keytab::count(s) };
                    if count > 0 {
                        push(&mut rows, What::Key(s.name), t, toggle, count);
                    }
                }
            }
        }
    }
    assert!(slot <= SLOT_MASK + 1, "the tabs' text needs {slot} slots, more than {}", SLOT_MASK + 1);
    let texts = Texts::new(slot as usize);
    for (t, tab) in TABS.iter().enumerate() {
        texts.set(tab_slot(t), tab.name);
        texts.set(section_slot(t), tab.section);
    }
    let current = rows.iter().map(|_| AtomicI32::new(0)).collect();
    let modified = rows.iter().map(|_| AtomicBool::new(false)).collect();
    Plan {
        rows,
        tab_rows,
        current,
        modified,
        texts,
    }
}

static PLAN: OnceLock<Plan> = OnceLock::new();

/// The tabs' rows, made at the first Settings screen (when the mouse and
/// keyboard's settings are known).
fn plan() -> &'static Plan {
    PLAN.get_or_init(|| {
        let keys = mnk::settings();
        let plan = make_plan(&keys);
        refresh_with(&plan, &keys);
        println!(
            "settings       native tabs: {} rows ({} PICTURE, {} UNTESTED, {} KEYS)",
            plan.rows.len(),
            plan.tab_rows[0].len(),
            plan.tab_rows[1].len(),
            plan.tab_rows[2].len()
        );
        plan
    })
}

/// The last refusal of a row's change ([`row_set`]): its row and why.
static NOTE: Mutex<Option<(usize, String)>> = Mutex::new(None);

/// Every row's value and text read again from the settings.
fn refresh(plan: &Plan) {
    let keys = if plan.tab_rows[2].is_empty() { Vec::new() } else { mnk::settings() };
    refresh_with(plan, &keys);
}

fn refresh_with(plan: &Plan, keys: &[SettingInfo]) {
    let note = NOTE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for (ix, row) in plan.rows.iter().enumerate() {
        let (current, modified, label, mut about) = match row.what {
            What::Option(i) => option_text(row, i),
            What::Key(name) => match keys.iter().find(|s| s.name == name) {
                Some(s) => key_text(row, s),
                None => (0, false, name.to_owned(), "Mouse and keyboard is off.".to_owned()),
            },
        };
        if let Some((_, why)) = note.as_ref().filter(|(at, _)| *at == ix) {
            about.push('\n');
            about.push_str(why);
        }
        plan.current[ix].store(current, Ordering::Release);
        plan.modified[ix].store(modified, Ordering::Release);
        plan.texts.set(row.label, &label);
        plan.texts.set(row.about, &about);
    }
}

/// An option's row as F10 shows it: its value, whether it is off its
/// default, its label and its description.
fn option_text(row: &Row, i: usize) -> (i32, bool, String, String) {
    let def = &SETTINGS[i];
    let Some(sh) = super::shown(i) else {
        return (0, false, def.label.to_owned(), def.about.to_owned());
    };
    let pick = sh.picks.get(sh.at).cloned().unwrap_or_default();
    let mut about = def.about.to_owned();
    match &sh.env {
        Some((text, var)) => {
            about.push_str(&format!("\nStarted with {var}={text}; a change here overrides it for this run (saved to the file)."));
        }
        None => {
            about.push('\n');
            about.push_str(&super::file::when(sh.when));
            if !sh.status.is_empty() {
                about.push(' ');
                about.push_str(&sh.status);
            }
        }
    }
    if sh.unhooked {
        about.push_str("\nNo hooks for this build: the title's settings are not changed.");
    }
    if row.toggle {
        about.push_str(&format!("\nNow: {}.", sh.env.as_ref().map_or(pick, |(text, _)| format!("{text} (environment)"))));
        let on = sh.value.is_some_and(|v| v != 0.0);
        (i32::from(on), sh.at != 0, def.label.to_owned(), about)
    } else {
        let value = sh.env.as_ref().map_or(pick, |(text, _)| format!("{text} (environment)"));
        (sh.at as i32, sh.at != 0, format!("{}: {value}", def.label), about)
    }
}

/// A mouse and keyboard setting's row as F10's Keys page shows it.
fn key_text(row: &Row, s: &SettingInfo) -> (i32, bool, String, String) {
    let about = format!("{}\n{}", keytab::about_text(s), keytab::when_text());
    let modified = !s.value.trim().eq_ignore_ascii_case(s.default.trim()) && !s.value.trim().is_empty();
    if row.toggle {
        (i32::from(s.value.trim() == "1"), modified, s.label.to_owned(), about)
    } else {
        (keytab::index_of(s) as i32, modified, format!("{}: {}", s.label, keytab::setting_text(s)), about)
    }
}

/// The pick that switches option `i` on or off: its default where that
/// runs with the same value, else the choice.
fn toggle_pick(i: usize, on: bool) -> Option<usize> {
    let want = if on { 1.0 } else { 0.0 };
    if super::shown(i).is_some_and(|sh| sh.default == Some(want)) {
        return None;
    }
    SETTINGS[i].choices.iter().position(|c| c.value == want)
}

/// Row `ix` set to `to` (a slider's value, a toggle's 0 or 1) by the player.
fn row_set(ix: usize, to: i32) {
    let Some(plan) = PLAN.get() else { return };
    let Some(row) = plan.rows.get(ix) else { return };
    let to = to.clamp(0, row.count.saturating_sub(1) as i32);
    if plan.current[ix].load(Ordering::Acquire) == to {
        return;
    }
    let done = match row.what {
        What::Option(i) => {
            let pick = if row.toggle { toggle_pick(i, to != 0) } else { (to as usize).checked_sub(1) };
            super::set_option(i, pick, "pause menu")
        }
        What::Key(name) => match mnk::settings().into_iter().find(|s| s.name == name) {
            Some(s) => {
                let value = if row.toggle { Some(if to != 0 { "1" } else { "0" }.to_owned()) } else { keytab::value_at(&s, to as usize) };
                match value {
                    Some(v) => keytab::set(&s, &v, "pause menu"),
                    None => Err(format!("no value {to} for {name}")),
                }
            }
            None => Err("mouse and keyboard is off".to_owned()),
        },
    };
    *NOTE.lock().unwrap_or_else(|e| e.into_inner()) = done.err().map(|why| (ix, why));
    // A refused change puts the row back.
    changed();
}

static UI_GEN: AtomicU32 = AtomicU32::new(1);
static DIRTY: AtomicBool = AtomicBool::new(false);
static QUIET_TOGGLE: AtomicBool = AtomicBool::new(false);

/// An option or a mouse and keyboard setting changed (F10, the tabs, the
/// screen's own rows): the rows read again at the screen's next update.
pub fn changed() {
    UI_GEN.fetch_add(1, Ordering::AcqRel);
    DIRTY.store(true, Ordering::Release);
}

fn row_current(ix: usize) -> i32 {
    PLAN.get().and_then(|p| p.current.get(ix)).map_or(0, |c| c.load(Ordering::Acquire))
}

fn row_modified(ix: usize) -> bool {
    PLAN.get().and_then(|p| p.modified.get(ix)).is_some_and(|m| m.load(Ordering::Acquire))
}

fn row_max(ix: usize) -> i32 {
    PLAN.get().and_then(|p| p.rows.get(ix)).map_or(0, |r| r.count.saturating_sub(1) as i32)
}

// ---------------------------------------------------------------------------
// The title's functions and row layouts (build 1.0.2.1, checked 2026-12-21)
// ---------------------------------------------------------------------------

/// `add_category(screen, &category, id, label, style)`.
const RVA_ADD_CATEGORY: usize = 0x023A_5790;
/// `find_or_create_section(page, &{heading, order}) -> section` (the row builder's).
const RVA_FIND_OR_CREATE_SECTION: usize = 0x0239_E120;
/// A section's item list grown to a capacity.
const RVA_VEC_GROW: usize = 0x022B_E480;
/// Sections sorted by their order, highest first; the rows counted.
const RVA_SORT_AND_COUNT_SECTIONS: usize = 0x0239_E0A0;
const RVA_SET_ROW_COUNT: usize = 0x0230_F020;
/// On the page's list at +0x228.
const RVA_SET_VISIBLE_ITEM_COUNT: usize = 0x05A0_ECA0;
/// The data binding's pushes: `push(field, value, path, property)`.
const RVA_PUSH_BOOL: usize = 0x0239_EEE0;
const RVA_PUSH_I32: usize = 0x023A_38E0;
/// A row's base sync (its enabled flag).
const RVA_TOGGLE_SYNC_BASE: usize = 0x0239_EEC0;
/// A toggle's value set as the title sets it (its iface told).
const RVA_SET_BOOL_FIELD: usize = 0x022D_A9F0;
/// `refresh(screen)`: the selected row's description again.
const RVA_REFRESH_DESCRIPTION: usize = 0x0239_B480;

// The stock slider's vtable (0x61CACA0) slots 1 to 6.
const RVA_SLIDER_GET_IFACE: usize = 0x023A_34A0;
const RVA_SLIDER_GET_DESC: usize = 0x0238_1C20;
const RVA_SLIDER_ISA: usize = 0x023A_34D0;
const RVA_SLIDER_RTTI_20: usize = 0x023A_3510;
const RVA_SLIDER_RTTI_28: usize = 0x023A_3530;
const RVA_SLIDER_RTTI_30: usize = 0x022F_BBA0;
// The stock toggle's vtable (0x61C5F50) slots 1 to 7.
const RVA_TOGGLE_GET_IFACE: usize = 0x0239_F880;
const RVA_TOGGLE_GET_DESC: usize = 0x0238_1F50;
const RVA_BASE_ISA: usize = 0x0239_EE10;
const RVA_BASE_RTTI_20: usize = 0x0239_EE40;
const RVA_BASE_RTTI_28: usize = 0x0018_AB70;
const RVA_BASE_RTTI_30: usize = 0x0224_D620;
const RVA_NOOP_RET: usize = 0x0000_4380;
const RVA_RET_ZERO: usize = 0x0000_4810;
// The rows' second vtable (0x61C5DF0) slots 1 to 4.
const RVA_VT1_GET_LABEL: usize = 0x0239_ECA0;
const RVA_VT1_SLOT2: usize = 0x0042_6320;
const RVA_VT1_SLOT3: usize = 0x0001_CEF0;
const RVA_VT1_SLOT4: usize = 0x0239_ECB0;
// The rows' third vtable (0x61C5E20) slots 1 to 3.
const RVA_VT2_GET_DESC: usize = 0x0239_EB80;
const RVA_VT2_SLOT2: usize = 0x0222_1120;
const RVA_VT2_GET_SUBDESC: usize = 0x0239_EB90;

const WIDGET_SLIDER_INT: u32 = 0xE870_16BD;
const WIDGET_TOGGLE_BOOL: u32 = 0x21FD_55A2;
const TOGGLE_BINDING_TAG: u32 = 0x471B_54F1;

const HASH_LABEL: u32 = 0xACEC_22BE;
const HASH_DESC: u32 = 0x2A6B_6DFE;
const HASH_IS_ENABLED: u32 = 0x769B_5CD3;
const HASH_IS_MODIFIED: u32 = 0x654F_7DF1;
const HASH_SLIDER_VALUE: u32 = 0xF4E5_3011;
const HASH_SLIDER_MAX: u32 = 0x2463_6400;
const HASH_SLIDER_VAL_MINUS_MIN: u32 = 0x3DBC_F2F4;
const HASH_SLIDER_MAX_MINUS_MIN: u32 = 0x3790_F4F2;

/// The page model: the screen's +0x1008.
const PAGE_AT: usize = 0x1008;
/// On the page model: its tab's category, and its rows-changed flag.
const PAGE_CATEGORY_AT: usize = 0x22C;
const PAGE_DIRTY_AT: usize = 0x230;
const PAGE_LIST_AT: usize = 0x228;
/// On the screen: its rows-changed flag (`screen_update` reads it first).
const SCREEN_DIRTY_AT: usize = 0x1B8C;

#[repr(C)]
struct SectionInfo {
    heading: u32,
    order: u32,
}

#[repr(C)]
struct Section {
    cap: u32,
    count: u32,
    items: *mut *mut c_void,
    heading: u32,
    order: u32,
    has_visible: u8,
    _pad: [u8; 7],
}

#[repr(C)]
struct SliderItem {
    vtable0: *const [usize; 10],
    vtable1: *const [usize; 5],
    vtable2: *const [usize; 9],
    order: u32,
    label: u32,
    about: u32,
    disabled_reason: u32,
    _pad28: u32,
    extra: u32,
    sub_about: u32,
    widget: u32,
    vis_state: u8,
    is_enabled: u8,
    is_modified: u8,
    _pad3b: [u8; 5],
    _reserved40: [u8; 0x20],
    iface: *const [usize; 2],
    value: i32,
    min: i32,
    max: i32,
    step: i32,
    value_minus_min: i32,
    max_minus_min: i32,
    // Ours, past the title's 0x80 bytes.
    row: u32,
    last_gen: u32,
}

#[repr(C)]
struct ToggleItem {
    vtable0: *const [usize; 10],
    vtable1: *const [usize; 5],
    vtable2: *const [usize; 9],
    order: u32,
    label: u32,
    about: u32,
    disabled_reason: u32,
    _pad28: u32,
    extra: u32,
    sub_about: u32,
    widget: u32,
    vis_state: u8,
    is_enabled: u8,
    is_modified: u8,
    _pad3b: [u8; 5],
    _flags40: [u8; 8],
    iface: *const [usize; 2],
    tag: u32,
    value: u8,
    _pad55: [u8; 3],
    // Ours, past the title's 0x58 bytes.
    row: u32,
    last_gen: u32,
}

// The title's layouts: the stock constructors (slider in `settings_menu_make_row`
// at +0x23A11EA, toggle at +0x239F700) and the row builder's section loop.
const _: () = {
    assert!(size_of::<SectionInfo>() == 0x08);
    assert!(size_of::<Section>() == 0x20);
    assert!(offset_of!(Section, count) == 0x04);
    assert!(offset_of!(Section, items) == 0x08);
    assert!(offset_of!(Section, heading) == 0x10);
    assert!(offset_of!(Section, has_visible) == 0x18);
    assert!(offset_of!(SliderItem, label) == 0x1C);
    assert!(offset_of!(SliderItem, about) == 0x20);
    assert!(offset_of!(SliderItem, widget) == 0x34);
    assert!(offset_of!(SliderItem, vis_state) == 0x38);
    assert!(offset_of!(SliderItem, is_enabled) == 0x39);
    assert!(offset_of!(SliderItem, is_modified) == 0x3A);
    assert!(offset_of!(SliderItem, iface) == 0x60);
    assert!(offset_of!(SliderItem, value) == 0x68);
    assert!(offset_of!(SliderItem, max) == 0x70);
    assert!(offset_of!(SliderItem, value_minus_min) == 0x78);
    assert!(offset_of!(SliderItem, max_minus_min) == 0x7C);
    assert!(offset_of!(SliderItem, row) == 0x80);
    assert!(offset_of!(ToggleItem, label) == 0x1C);
    assert!(offset_of!(ToggleItem, about) == 0x20);
    assert!(offset_of!(ToggleItem, widget) == 0x34);
    assert!(offset_of!(ToggleItem, vis_state) == 0x38);
    assert!(offset_of!(ToggleItem, iface) == 0x48);
    assert!(offset_of!(ToggleItem, tag) == 0x50);
    assert!(offset_of!(ToggleItem, value) == 0x54);
    assert!(offset_of!(ToggleItem, row) == 0x58);
};

struct Vtables {
    slider_vt0: [usize; 10],
    slider_vt1: [usize; 5],
    slider_vt2: [usize; 9],
    slider_iface: [usize; 2],
    toggle_vt0: [usize; 10],
    toggle_vt1: [usize; 5],
    toggle_vt2: [usize; 9],
    toggle_iface: [usize; 2],
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static VTABLES: OnceLock<Vtables> = OnceLock::new();

/// The rows' vtables: the title's methods where ours are not needed. A
/// row's first vtable has 10 slots; the iface vtable follows it in the
/// title's (slot 10, the iface's destructor, adjusts by the iface's offset).
fn vtables(base: usize) -> Vtables {
    let vt1 = |dtor: usize| [dtor, base + RVA_VT1_GET_LABEL, base + RVA_VT1_SLOT2, base + RVA_VT1_SLOT3, base + RVA_VT1_SLOT4];
    let vt2 = |dtor: usize| {
        [
            dtor,
            base + RVA_VT2_GET_DESC,
            base + RVA_VT2_SLOT2,
            base + RVA_VT2_GET_SUBDESC,
            base + RVA_VT2_SLOT2,
            base + RVA_RET_ZERO,
            base + RVA_NOOP_RET,
            base + RVA_RET_ZERO,
            base + RVA_NOOP_RET,
        ]
    };
    Vtables {
        slider_vt0: [
            slider_drop as *const () as usize,
            base + RVA_SLIDER_GET_IFACE,
            base + RVA_SLIDER_GET_DESC,
            slider_isa as *const () as usize,
            base + RVA_SLIDER_RTTI_20,
            base + RVA_SLIDER_RTTI_28,
            base + RVA_SLIDER_RTTI_30,
            slider_init as *const () as usize,
            row_visible as *const () as usize,
            slider_sync as *const () as usize,
        ],
        slider_vt1: vt1(slider_drop_8 as *const () as usize),
        slider_vt2: vt2(slider_drop_16 as *const () as usize),
        slider_iface: [slider_drop_iface as *const () as usize, slider_applied as *const () as usize],
        toggle_vt0: [
            toggle_drop as *const () as usize,
            base + RVA_TOGGLE_GET_IFACE,
            base + RVA_TOGGLE_GET_DESC,
            toggle_isa as *const () as usize,
            base + RVA_BASE_RTTI_20,
            base + RVA_BASE_RTTI_28,
            base + RVA_BASE_RTTI_30,
            base + RVA_NOOP_RET,
            row_visible as *const () as usize,
            toggle_sync as *const () as usize,
        ],
        toggle_vt1: vt1(toggle_drop_8 as *const () as usize),
        toggle_vt2: vt2(toggle_drop_16 as *const () as usize),
        toggle_iface: [toggle_drop_iface as *const () as usize, toggle_changed as *const () as usize],
    }
}

type PushBool = unsafe extern "system" fn(*mut u8, u8, *mut c_void, u32);
type PushI32 = unsafe extern "system" fn(*mut i32, i32, *mut c_void, u32);

/// The row's text keys with their [`GEN_BIT`] flipped, pushed to the
/// binding, once per change ([`changed`]). Whether they were.
///
/// # Safety
/// Pointers into a live row; `path` the binding's or null.
unsafe fn sync_text(base: usize, last_gen: *mut u32, label: *mut u32, about: *mut u32, path: *mut c_void) -> bool {
    let now = UI_GEN.load(Ordering::Acquire);
    // SAFETY: the caller's row.
    unsafe {
        if *last_gen == now {
            return false;
        }
        *last_gen = now;
        let (l, a) = (*label ^ GEN_BIT, *about ^ GEN_BIT);
        if !path.is_null() {
            let push: unsafe extern "system" fn(*mut u32, u32, *mut c_void, u32) = std::mem::transmute(base + RVA_PUSH_I32);
            push(label, l, path, HASH_LABEL);
            push(about, a, path, HASH_DESC);
        }
        *label = l;
        *about = a;
    }
    true
}

/// A push that tells the binding even when the value is the same (`force`).
///
/// # Safety
/// `field` in a live row; `path` the binding's.
unsafe fn push_i32_told(push: PushI32, field: *mut i32, to: i32, path: *mut c_void, hash: u32, force: bool) {
    // SAFETY: the caller's row.
    unsafe {
        if force && *field == to {
            *field = to.wrapping_sub(1);
        }
        push(field, to, path, hash);
        *field = to;
    }
}

unsafe extern "system" fn slider_drop(this: *mut SliderItem, flags: u32) -> *mut c_void {
    if !this.is_null() && flags & 1 != 0 {
        // SAFETY: made by `Box::into_raw` in `slider`, and the title drops a row once.
        drop(unsafe { Box::from_raw(this) });
    }
    this.cast()
}

unsafe extern "system" fn slider_drop_8(sub: *mut c_void, flags: u32) -> *mut c_void {
    if sub.is_null() {
        return sub;
    }
    // SAFETY: the row's second vtable pointer, at +8.
    unsafe { slider_drop(sub.cast::<u8>().sub(0x08).cast(), flags) }
}

unsafe extern "system" fn slider_drop_16(sub: *mut c_void, flags: u32) -> *mut c_void {
    if sub.is_null() {
        return sub;
    }
    // SAFETY: the row's third vtable pointer, at +0x10.
    unsafe { slider_drop(sub.cast::<u8>().sub(0x10).cast(), flags) }
}

unsafe extern "system" fn slider_drop_iface(sub: *mut c_void, flags: u32) -> *mut c_void {
    if sub.is_null() {
        return sub;
    }
    // SAFETY: the row's iface, at +0x60.
    unsafe { slider_drop(sub.cast::<u8>().sub(0x60).cast(), flags) }
}

/// A row's type test (vtable slot 3, `is_a(this, &type_id)`).
type IsA = unsafe extern "system" fn(*mut c_void, *const u32) -> u8;

/// A row's type test: the title's (`stock`), except while the title
/// restores rows of our tabs ([`RESTORING`]): the row is put back to its
/// default and the answer is no, so the title's restore passes it by.
///
/// # Safety
/// `this` our live row, `id` the title's type id.
unsafe fn row_isa(this: *mut c_void, id: *const u32, row: u32, stock: usize) -> u8 {
    if RESTORING.load(Ordering::Acquire) {
        restore_visit(this as usize, row as usize);
        return 0;
    }
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || id.is_null() {
        return 0;
    }
    // SAFETY: the title's type test (this image) on our row, laid out as its own.
    unsafe {
        let isa: IsA = std::mem::transmute(base + stock);
        isa(this, id)
    }
}

unsafe extern "system" fn slider_isa(this: *mut SliderItem, id: *const u32) -> u8 {
    if this.is_null() {
        return 0;
    }
    // SAFETY: our live row.
    unsafe { row_isa(this.cast(), id, (*this).row, RVA_SLIDER_ISA) }
}

unsafe extern "system" fn toggle_isa(this: *mut ToggleItem, id: *const u32) -> u8 {
    if this.is_null() {
        return 0;
    }
    // SAFETY: our live row.
    unsafe { row_isa(this.cast(), id, (*this).row, RVA_BASE_ISA) }
}

unsafe extern "system" fn slider_init(this: *mut SliderItem) {
    if this.is_null() {
        return;
    }
    // SAFETY: our live row.
    unsafe {
        let (min, max) = ((*this).min, (*this).max);
        let v = row_current((*this).row as usize).clamp(min, max);
        (*this).value = v;
        (*this).value_minus_min = v - min;
        (*this).max_minus_min = (max - min).max(1);
        (*this).is_enabled = 1;
        (*this).is_modified = u8::from(row_modified((*this).row as usize));
    }
}

/// Every row is shown and can be changed (as in F10).
unsafe extern "system" fn row_visible(this: *mut u8) -> u8 {
    if !this.is_null() {
        // SAFETY: our live row's visibility state (+0x38).
        unsafe { this.add(0x38).write(0) };
    }
    1
}

unsafe extern "system" fn slider_sync(this: *mut SliderItem, path: *mut c_void) {
    let base = BASE.load(Ordering::Acquire);
    if this.is_null() || base == 0 {
        return;
    }
    // SAFETY: the title's functions (this image), our live row.
    unsafe {
        let push_bool: PushBool = std::mem::transmute(base + RVA_PUSH_BOOL);
        let push_i32: PushI32 = std::mem::transmute(base + RVA_PUSH_I32);
        let new_gen = sync_text(base, &raw mut (*this).last_gen, &raw mut (*this).label, &raw mut (*this).about, path);
        let ix = (*this).row as usize;
        let min = (*this).min;
        let max = row_max(ix).max(min);
        let v = row_current(ix).clamp(min, max);
        push_bool(&raw mut (*this).is_modified, u8::from(row_modified(ix)), path, HASH_IS_MODIFIED);
        push_bool(&raw mut (*this).is_enabled, 1, path, HASH_IS_ENABLED);
        push_i32(&raw mut (*this).max, max, path, HASH_SLIDER_MAX);
        push_i32_told(push_i32, &raw mut (*this).value, v, path, HASH_SLIDER_VALUE, new_gen);
        push_i32_told(push_i32, &raw mut (*this).value_minus_min, v - min, path, HASH_SLIDER_VAL_MINUS_MIN, new_gen);
        push_i32(&raw mut (*this).max_minus_min, (max - min).max(1), path, HASH_SLIDER_MAX_MINUS_MIN);
    }
}

/// The player moved the slider: its value is the row's.
unsafe extern "system" fn slider_applied(iface: *mut c_void) {
    if iface.is_null() {
        return;
    }
    // SAFETY: the iface of our live row, at +0x60.
    let (ix, v) = unsafe {
        let this = iface.cast::<u8>().sub(0x60).cast::<SliderItem>();
        ((*this).row as usize, (*this).value.clamp((*this).min, (*this).max))
    };
    row_set(ix, v);
}

unsafe extern "system" fn toggle_drop(this: *mut ToggleItem, flags: u32) -> *mut c_void {
    if !this.is_null() && flags & 1 != 0 {
        // SAFETY: made by `Box::into_raw` in `toggle`, and the title drops a row once.
        drop(unsafe { Box::from_raw(this) });
    }
    this.cast()
}

unsafe extern "system" fn toggle_drop_8(sub: *mut c_void, flags: u32) -> *mut c_void {
    if sub.is_null() {
        return sub;
    }
    // SAFETY: the row's second vtable pointer, at +8.
    unsafe { toggle_drop(sub.cast::<u8>().sub(0x08).cast(), flags) }
}

unsafe extern "system" fn toggle_drop_16(sub: *mut c_void, flags: u32) -> *mut c_void {
    if sub.is_null() {
        return sub;
    }
    // SAFETY: the row's third vtable pointer, at +0x10.
    unsafe { toggle_drop(sub.cast::<u8>().sub(0x10).cast(), flags) }
}

unsafe extern "system" fn toggle_drop_iface(sub: *mut c_void, flags: u32) -> *mut c_void {
    if sub.is_null() {
        return sub;
    }
    // SAFETY: the row's iface, at +0x48.
    unsafe { toggle_drop(sub.cast::<u8>().sub(0x48).cast(), flags) }
}

unsafe extern "system" fn toggle_sync(this: *mut ToggleItem, path: *mut c_void) {
    let base = BASE.load(Ordering::Acquire);
    if this.is_null() || base == 0 {
        return;
    }
    // SAFETY: the title's functions (this image), our live row.
    unsafe {
        let sync_base: unsafe extern "system" fn(*mut ToggleItem, *mut c_void) = std::mem::transmute(base + RVA_TOGGLE_SYNC_BASE);
        let push_bool: PushBool = std::mem::transmute(base + RVA_PUSH_BOOL);
        sync_text(base, &raw mut (*this).last_gen, &raw mut (*this).label, &raw mut (*this).about, path);
        let ix = (*this).row as usize;
        let want = u8::from(row_current(ix) != 0);
        if (*this).value != want {
            // Set as the title sets it, without taking it for the player's change.
            let set_bool: unsafe extern "system" fn(*mut u8, u8, u32) = std::mem::transmute(base + RVA_SET_BOOL_FIELD);
            let was = QUIET_TOGGLE.swap(true, Ordering::AcqRel);
            set_bool(&raw mut (*this).value, want, 0);
            QUIET_TOGGLE.store(was, Ordering::Release);
        }
        sync_base(this, path);
        push_bool(&raw mut (*this).is_modified, u8::from(row_modified(ix)), path, HASH_IS_MODIFIED);
    }
}

/// A toggle's value changed (the iface's second slot): the player's change
/// unless [`toggle_sync`] is setting it.
unsafe extern "system" fn toggle_changed(iface: *mut c_void, _rdx: usize, _r8: usize, field: *mut c_void) {
    if iface.is_null() || QUIET_TOGGLE.load(Ordering::Acquire) {
        return;
    }
    // The value's field: the iface's +0xC (the row's +0x54).
    // SAFETY: the iface of our live row, at +0x48.
    unsafe {
        if field != iface.cast::<u8>().add(0x0C).cast() {
            return;
        }
        let this = iface.cast::<u8>().sub(0x48).cast::<ToggleItem>();
        row_set((*this).row as usize, i32::from((*this).value != 0));
    }
}

fn slider(vt: &'static Vtables, order: u32, ix: usize, count: usize, label: u32, about: u32) -> *mut c_void {
    let max = count.saturating_sub(1).min(i32::MAX as usize) as i32;
    let v = row_current(ix).clamp(0, max);
    Box::into_raw(Box::new(SliderItem {
        vtable0: &vt.slider_vt0,
        vtable1: &vt.slider_vt1,
        vtable2: &vt.slider_vt2,
        order,
        label,
        about,
        disabled_reason: 0,
        _pad28: 0,
        extra: 0,
        sub_about: 0,
        widget: WIDGET_SLIDER_INT,
        vis_state: 0,
        is_enabled: 1,
        is_modified: 0,
        _pad3b: [0; 5],
        _reserved40: [0; 0x20],
        iface: &vt.slider_iface,
        value: v,
        min: 0,
        max,
        step: 1,
        value_minus_min: v,
        max_minus_min: max.max(1),
        row: ix as u32,
        last_gen: UI_GEN.load(Ordering::Acquire),
    }))
    .cast()
}

fn toggle(vt: &'static Vtables, order: u32, ix: usize, label: u32, about: u32) -> *mut c_void {
    Box::into_raw(Box::new(ToggleItem {
        vtable0: &vt.toggle_vt0,
        vtable1: &vt.toggle_vt1,
        vtable2: &vt.toggle_vt2,
        order,
        label,
        about,
        disabled_reason: 0,
        _pad28: 0,
        extra: 0,
        sub_about: 0,
        widget: WIDGET_TOGGLE_BOOL,
        vis_state: 0,
        is_enabled: 1,
        is_modified: 0,
        _pad3b: [0; 5],
        _flags40: [0; 8],
        iface: &vt.toggle_iface,
        tag: TOGGLE_BINDING_TAG,
        value: u8::from(row_current(ix) != 0),
        _pad55: [0; 3],
        row: ix as u32,
        last_gen: UI_GEN.load(Ordering::Acquire),
    }))
    .cast()
}

/// A row added to a section as the row builder adds one: its init and
/// visibility asked (slots 7 and 8), then appended, the list grown first.
///
/// # Safety
/// `section` the title's, `item` one of ours.
unsafe fn push_item(base: usize, section: *mut Section, item: *mut c_void) {
    if section.is_null() || item.is_null() {
        return;
    }
    // SAFETY: the title's section and function; our row and its vtable.
    unsafe {
        let vt0 = *(item as *const *const usize);
        let (count, cap) = ((*section).count, (*section).cap);
        if count == cap {
            let grow: unsafe extern "system" fn(*mut Section, u32) = std::mem::transmute(base + RVA_VEC_GROW);
            grow(section, if cap < 2 { cap + 1 } else { cap + cap / 2 });
        }
        let (items, count, cap) = ((*section).items, (*section).count, (*section).cap);
        if items.is_null() || count >= cap {
            let drop: unsafe extern "system" fn(*mut c_void, u32) -> *mut c_void = std::mem::transmute(*vt0);
            drop(item, 1);
            return;
        }
        let init: unsafe extern "system" fn(*mut c_void) = std::mem::transmute(*vt0.add(7));
        let visible: unsafe extern "system" fn(*mut c_void) -> u8 = std::mem::transmute(*vt0.add(8));
        init(item);
        visible(item);
        items.add(count as usize).write(item);
        (*section).count = count + 1;
    }
}

// ---------------------------------------------------------------------------
// The hooks' entry points (apps/larp `settings_menu`)
// ---------------------------------------------------------------------------

/// The title's image is at `base` and the screen's functions are hooked.
pub fn hooked(base: usize) {
    BASE.store(base, Ordering::Release);
    VTABLES.get_or_init(|| vtables(base));
}

/// A tab to add: `add_category(screen, &category, id, label, TAB_STYLE)`.
pub struct NativeTab {
    pub category: u32,
    pub id: u32,
    pub label: u32,
}

/// The tabs to add after the display tab and the graphics tab: KEYS only
/// while mouse and keyboard is on.
pub fn tabs() -> Vec<NativeTab> {
    if !enabled() || BASE.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    let plan = plan();
    TABS.iter()
        .enumerate()
        .filter(|&(t, _)| !plan.tab_rows[t].is_empty())
        .map(|(t, tab)| NativeTab {
            category: tab.category,
            id: tab.id,
            label: TEXT_BASE | tab_slot(t),
        })
        .collect()
}

static TABS_ADDED: AtomicBool = AtomicBool::new(true);

/// `fill_tabs(screen)` begins.
pub fn tabs_begin() {
    TABS_ADDED.store(false, Ordering::Release);
}

/// The tabs were added after the display tab.
pub fn tabs_added() {
    TABS_ADDED.store(true, Ordering::Release);
}

/// `fill_tabs` ended without a display tab: whether the tabs are to be
/// appended (once).
pub fn tabs_missing() -> bool {
    !TABS_ADDED.swap(true, Ordering::AcqRel)
}

/// The title's `add_category`, for appending the tabs when no detour of it
/// gives one.
pub fn add_category_at() -> usize {
    BASE.load(Ordering::Acquire) + RVA_ADD_CATEGORY
}

/// After `fill_rows(page, &category)`: one of our tabs gets its section of
/// rows, and the page its counts again.
///
/// # Safety
/// `page` the screen's page model the title just filled.
pub unsafe fn filled(page: usize, category: u32) {
    let Some(t) = TABS.iter().position(|tab| tab.category == category) else { return };
    let base = BASE.load(Ordering::Acquire);
    if page == 0 || base == 0 {
        return;
    }
    let plan = plan();
    let vt = VTABLES.get_or_init(|| vtables(base));
    refresh(plan);
    let rows = &plan.tab_rows[t];
    let page = page as *mut u8;
    // SAFETY: the title's functions (this image) on its page model.
    unsafe {
        let find_or_create: unsafe extern "system" fn(*mut u8, *const SectionInfo) -> *mut Section =
            std::mem::transmute(base + RVA_FIND_OR_CREATE_SECTION);
        let sort_and_count: unsafe extern "system" fn(*mut u8, *mut u32) -> u32 = std::mem::transmute(base + RVA_SORT_AND_COUNT_SECTIONS);
        let set_row_count: unsafe extern "system" fn(*mut u8, u32) = std::mem::transmute(base + RVA_SET_ROW_COUNT);
        let set_visible_count: unsafe extern "system" fn(*mut u8, u32, u32) = std::mem::transmute(base + RVA_SET_VISIBLE_ITEM_COUNT);
        let info = SectionInfo {
            heading: TEXT_BASE | section_slot(t),
            order: 0,
        };
        let section = find_or_create(page, &info);
        if section.is_null() {
            println!("settings       native tabs: {}: no section", TABS[t].name);
            return;
        }
        // The builder sorts by order, highest first.
        let last = rows.len().saturating_sub(1);
        for (n, &ix) in rows.iter().enumerate() {
            let row = &plan.rows[ix];
            let (label, about) = (TEXT_BASE | row.label, TEXT_BASE | row.about);
            let order = (last - n) as u32;
            let item = if row.toggle { toggle(vt, order, ix, label, about) } else { slider(vt, order, ix, row.count, label, about) };
            push_item(base, section, item);
        }
        let mut visible = 0u32;
        let total = sort_and_count(page, &mut visible);
        let count = if total >= 2 { total - 1 } else { total };
        set_row_count(page, count);
        set_visible_count(page.add(PAGE_LIST_AT), visible, 0);
        static SAID: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];
        if !SAID[t].swap(true, Ordering::Relaxed) {
            println!(
                "settings       native tabs: {} filled: {} rows in its section, {count} counted, {visible} shown",
                TABS[t].name,
                (*section).count
            );
        }
    }
}

/// Before `screen_update(screen)`: after a change, every row's text and
/// value again, and the page's rows synced again when one of our tabs is
/// shown. Whether to refresh the description after it ([`after_update`]).
///
/// # Safety
/// `screen` the title's Settings screen.
pub unsafe fn before_update(screen: usize) -> bool {
    if screen == 0 {
        return false;
    }
    let dirty = DIRTY.swap(false, Ordering::AcqRel);
    // After a restore: the description again for a while ([`RESTORE_SETTLE_UPDATES`]).
    let again = REFRESH_AGAIN.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1)).is_ok();
    if !dirty && !again {
        return false;
    }
    let Some(plan) = PLAN.get() else { return false };
    if dirty {
        refresh(plan);
    }
    // SAFETY: the screen's page model (+0x1008) and flags.
    unsafe {
        let page = screen + PAGE_AT;
        let category = ((page + PAGE_CATEGORY_AT) as *const u32).read();
        if !TABS.iter().any(|t| t.category == category) {
            return false;
        }
        if dirty {
            ((page + PAGE_DIRTY_AT) as *mut u8).write(1);
            ((screen + SCREEN_DIRTY_AT) as *mut u8).write(1);
        }
    }
    true
}

/// Screen updates after a restore that refresh the description again: Restore
/// all is confirmed in the title's own dialog, and the screen, back from it,
/// shows the focused row's description as it was before (run nmenu-room-r3:
/// the row said "Speedometer: default (km/h)", its description still "off").
const RESTORE_SETTLE_UPDATES: u32 = 240;
static REFRESH_AGAIN: AtomicU32 = AtomicU32::new(0);

/// After `screen_update(screen)` when [`before_update`] said so.
///
/// # Safety
/// `screen` the title's Settings screen.
pub unsafe fn after_update(screen: usize) {
    let base = BASE.load(Ordering::Acquire);
    if screen == 0 || base == 0 {
        return;
    }
    // SAFETY: the title's function (this image) on its screen.
    unsafe {
        let refresh: unsafe extern "system" fn(usize) = std::mem::transmute(base + RVA_REFRESH_DESCRIPTION);
        refresh(screen);
    }
}

/// Set while the title's Restore default (the focused row) or Restore all
/// (every row of the shown tab) runs on one of our tabs ([`restore_begin`]).
/// The title finds each row it restores and asks its type ([`row_isa`]):
/// a slider kind gets its settings field set back through the field
/// binding at +0x40 (ours have none), the toggle kind is handed to the
/// setter of the title's built-in toggle (`0x239F7C0`, which writes that
/// toggle's game setting) when its +0x3A byte is set. Our rows are put
/// back by the layer instead and answer no.
static RESTORING: AtomicBool = AtomicBool::new(false);
/// The row put back last in this restore: the title asks each row twice.
static RESTORED_LAST: AtomicUsize = AtomicUsize::new(0);
/// Rows put back in this restore.
static RESTORED: AtomicUsize = AtomicUsize::new(0);
/// The tab of this restore (into [`TABS`]).
static RESTORE_TAB: AtomicUsize = AtomicUsize::new(0);

/// Before the title's Restore default or Restore all on `screen`: whether
/// one of our tabs is shown, its rows then put back as the title visits
/// them until [`restore_end`].
///
/// # Safety
/// `screen` the title's Settings screen.
pub unsafe fn restore_begin(screen: usize) -> bool {
    if screen == 0 || BASE.load(Ordering::Acquire) == 0 || PLAN.get().is_none() {
        return false;
    }
    // SAFETY: the screen's page model (+0x1008).
    let category = unsafe { ((screen + PAGE_AT + PAGE_CATEGORY_AT) as *const u32).read() };
    let Some(t) = TABS.iter().position(|tab| tab.category == category) else { return false };
    RESTORED_LAST.store(0, Ordering::Release);
    RESTORED.store(0, Ordering::Release);
    RESTORE_TAB.store(t, Ordering::Release);
    RESTORING.store(true, Ordering::Release);
    true
}

/// After the title's restore that [`restore_begin`] said was on our tab
/// (`all`: Restore all).
pub fn restore_end(all: bool) {
    RESTORING.store(false, Ordering::Release);
    REFRESH_AGAIN.store(RESTORE_SETTLE_UPDATES, Ordering::Release);
    let n = RESTORED.swap(0, Ordering::AcqRel);
    let tab = TABS.get(RESTORE_TAB.load(Ordering::Acquire)).map_or("?", |t| t.name);
    if all {
        println!("settings       native tabs: {tab}: restore all: {n} rows set back to default");
    } else {
        println!("settings       native tabs: {tab}: restore default: {n} rows set back to default");
    }
    changed();
}

/// During a restore: the row at `this` (row `ix`) back to its default, once.
fn restore_visit(this: usize, ix: usize) {
    if RESTORED_LAST.swap(this, Ordering::AcqRel) == this {
        return;
    }
    if row_restore(ix) {
        RESTORED.fetch_add(1, Ordering::AcqRel);
    }
}

/// Row `ix` back to its default the way F10's reset does it (an option
/// the environment fixes is left as it is). Whether it was changed.
fn row_restore(ix: usize) -> bool {
    let Some(plan) = PLAN.get() else { return false };
    let Some(row) = plan.rows.get(ix) else { return false };
    let done = match row.what {
        What::Option(i) => match super::shown(i) {
            Some(sh) if sh.at != 0 && sh.env.is_none() => super::set_option(i, None, "pause menu, restore"),
            _ => return false,
        },
        What::Key(name) => match mnk::settings().into_iter().find(|s| s.name == name) {
            Some(s) if !s.value.trim().is_empty() && !s.value.trim().eq_ignore_ascii_case(s.default.trim()) => {
                keytab::set(&s, &s.default, "pause menu, restore")
            }
            _ => return false,
        },
    };
    let ok = done.is_ok();
    *NOTE.lock().unwrap_or_else(|e| e.into_inner()) = done.err().map(|why| (ix, why));
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    fn key(name: &'static str, value: &str, choices: &'static [(&'static str, &'static str)], range: Option<(f64, f64, f64)>) -> SettingInfo {
        SettingInfo {
            name,
            label: name,
            value: value.to_owned(),
            default: value.to_owned(),
            choices,
            range,
            about: "about",
        }
    }

    fn keys() -> Vec<SettingInfo> {
        vec![
            key("InvertY", "0", &[("0", "Off"), ("1", "On")], None),
            key("SprintMode", "click", &[("click", "Click"), ("hold", "Hold")], None),
            key("Sensitivity", "0.1", &[], Some((0.02, 0.5, 0.005))),
        ]
    }

    fn read(hash: u32, plan: &Plan) -> String {
        let p = plan.texts.ptr(hash).expect("a slot");
        // SAFETY: our NUL-terminated buffer.
        unsafe { CStr::from_ptr(p.cast()) }.to_str().unwrap().to_owned()
    }

    #[test]
    fn the_text_keys_are_the_named_hash_s() {
        assert_eq!(joaat("larp_native_menu") & TEXT_MASK, TEXT_BASE);
        assert_ne!(TEXT_BASE, 0xBEBE_0000);
    }

    #[test]
    fn every_option_of_f10s_pages_has_one_row() {
        let plan = make_plan(&keys());
        for (t, page) in super::super::MENU_PAGES.iter().enumerate() {
            let want = super::super::menu_options(*page);
            let have: Vec<usize> = plan.tab_rows[t]
                .iter()
                .map(|&ix| match plan.rows[ix].what {
                    What::Option(i) => i,
                    other => panic!("not an option on an options tab: {other:?}"),
                })
                .collect();
            assert_eq!(have, want, "{page:?}");
        }
        let n = super::super::menu_options(Page::Picture).len() + super::super::menu_options(Page::Untested).len();
        assert!(n > 100, "F10 shows {n} options");
        assert!(SETTINGS.iter().any(|d| d.at_launch()));
        assert!(plan.rows.iter().all(|r| !matches!(r.what, What::Option(i) if SETTINGS[i].at_launch())));
        assert_eq!(plan.tab_rows[2].len(), 3);
    }

    #[test]
    fn no_row_or_text_slot_twice() {
        let plan = make_plan(&keys());
        let mut whats = std::collections::HashSet::new();
        let mut slots = std::collections::HashSet::new();
        for t in 0..TABS.len() {
            assert!(slots.insert(tab_slot(t)) && slots.insert(section_slot(t)));
        }
        for r in &plan.rows {
            assert!(whats.insert(r.what), "{:?} twice", r.what);
            assert!(slots.insert(r.label) && slots.insert(r.about), "slot twice");
            assert!(r.about <= SLOT_MASK);
        }
        let cats: std::collections::HashSet<u32> = TABS.iter().map(|t| t.category).collect();
        assert_eq!(cats.len(), TABS.len());
    }

    #[test]
    fn toggles_are_the_on_off_options_and_sliders_have_f10s_picks() {
        let plan = make_plan(&keys());
        for r in &plan.rows {
            match r.what {
                What::Option(i) => {
                    let def = &SETTINGS[i];
                    assert_eq!(r.toggle, super::super::is_switch(def), "{}", def.key);
                    if !r.toggle {
                        assert_eq!(r.count, def.choices.len() + 1, "{}: the default and every choice", def.key);
                    }
                }
                What::Key(name) => assert_eq!(r.toggle, name == "InvertY", "{name}"),
            }
        }
        let sens = plan.rows.iter().find(|r| r.what == What::Key("Sensitivity")).unwrap();
        assert_eq!(sens.count, 97);
        assert!(plan.rows.iter().any(|r| r.toggle) && plan.rows.iter().any(|r| !r.toggle));
    }

    #[test]
    fn every_row_text_resolves() {
        let keys = keys();
        let plan = make_plan(&keys);
        refresh_with(&plan, &keys);
        for (t, tab) in TABS.iter().enumerate() {
            assert_eq!(read(TEXT_BASE | tab_slot(t), &plan), tab.name);
            assert_eq!(read(TEXT_BASE | section_slot(t), &plan), tab.section);
        }
        for r in &plan.rows {
            let label = read(TEXT_BASE | r.label, &plan);
            let about = read(TEXT_BASE | r.about, &plan);
            // the generation bit leaves the slot
            assert_eq!(read(TEXT_BASE | r.label | GEN_BIT, &plan), label);
            match r.what {
                What::Option(i) => {
                    assert!(label.starts_with(SETTINGS[i].label), "{label}");
                    assert!(about.starts_with(SETTINGS[i].about), "{about}");
                }
                What::Key(name) => {
                    assert!(label.starts_with(name), "{label}");
                    assert!(about.starts_with("about"), "{about}");
                }
            }
        }
        let sens = plan.rows.iter().find(|r| r.what == What::Key("Sensitivity")).unwrap();
        assert_eq!(read(TEXT_BASE | sens.label, &plan), "Sensitivity: 0.1");
    }

    #[test]
    fn foreign_keys_are_left_to_the_title() {
        assert!(text(0x01C4_6AD2).is_none());
        assert!(text(0xBEBE_07FA).is_none());
    }

    #[test]
    fn long_texts_are_cut_at_a_char_boundary() {
        let t = Texts::new(2);
        let long = "\u{e9}".repeat(TEXT_CAP);
        t.set(1, &long);
        let p = t.ptr(1).unwrap();
        // SAFETY: our NUL-terminated buffer.
        let s = unsafe { CStr::from_ptr(p.cast()) }.to_str().unwrap();
        assert!(s.len() < TEXT_CAP && s.chars().all(|c| c == '\u{e9}'));
    }

    #[test]
    fn the_rows_type_test_is_ours_so_the_titles_restore_passes_them_by() {
        let vt = vtables(0x1_4000_0000);
        assert_eq!(vt.slider_vt0[3], slider_isa as *const () as usize);
        assert_eq!(vt.toggle_vt0[3], toggle_isa as *const () as usize);
        // No screen: not a restore of ours, nothing set.
        // SAFETY: a null screen is refused before it is read.
        assert!(!unsafe { restore_begin(0) });
        assert!(!RESTORING.load(Ordering::Acquire));
    }
}
