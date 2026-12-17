//! The plugin against a made-up Menyoo (the SDK's function table with recording stubs) and the
//! real swap engine's table, which reads roster.rs.

use std::ffi::{CStr, c_char};
use std::sync::Mutex;

use larp_protagonist_swap::api;
use mangrove_mods_api::{self as mods_api, ModsTable};
use menyoo_plugin_sdk::{ActionCallback, MenyooPluginApi, PluginContext, SliderCallback, ToggleCallback};

use super::*;

/// What the made-up Menyoo was asked: submenus (id, parent, title), actions (submenu, label,
/// callback, its data) and toasts (title, subtitle).
#[derive(Default)]
struct Seen {
    menus: Vec<(u32, u32, String)>,
    actions: Vec<(u32, String, usize, usize)>,
    toasts: Vec<(String, String)>,
    /// The toasts' bodies.
    bodies: Vec<String>,
    /// Switches: submenu, label, description, initial state, callback, its data.
    toggles: Vec<(u32, String, String, bool, usize, usize)>,
}

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
/// One test at a time: the made-up Menyoo's record is shared.
static ONE: Mutex<()> = Mutex::new(());

fn s(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() }
}

fn with<R>(f: impl FnOnce(&mut Seen) -> R) -> R {
    let mut g = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Seen::default))
}

extern "C" fn log(_: u32, _: *const c_char) {}
extern "C" fn notify(t: *const c_char, sub: *const c_char, body: *const c_char) {
    with(|w| {
        w.toasts.push((s(t), s(sub)));
        w.bodies.push(s(body));
    });
}
extern "C" fn zero() -> u64 {
    0
}
extern "C" fn rva(_: *const c_char) -> u64 {
    0
}
extern "C" fn read(_: u64, _: *mut u8, _: usize) -> bool {
    false
}
extern "C" fn write(_: u64, _: *const u8, _: usize) -> bool {
    false
}
extern "C" fn pos(_: *mut f32) -> bool {
    false
}
extern "C" fn teleport(_: f32, _: f32, _: f32) -> bool {
    false
}
fn new_menu(parent: u32, t: *const c_char) -> u32 {
    with(|w| {
        let id = 100 + w.menus.len() as u32;
        w.menus.push((id, parent, s(t)));
        id
    })
}
extern "C" fn submenu(t: *const c_char, _: *const c_char) -> u32 {
    new_menu(0, t)
}
extern "C" fn child(parent: u32, t: *const c_char, _: *const c_char) -> u32 {
    new_menu(parent, t)
}
extern "C" fn action(menu: u32, l: *const c_char, _: *const c_char, cb: ActionCallback, ud: usize) -> u32 {
    with(|w| {
        w.actions.push((menu, s(l), cb as usize, ud));
        w.actions.len() as u32
    })
}
extern "C" fn toggle(menu: u32, l: *const c_char, d: *const c_char, initial: bool, cb: ToggleCallback, ud: usize) -> u32 {
    with(|w| {
        w.toggles.push((menu, s(l), s(d), initial, cb as usize, ud));
        w.toggles.len() as u32
    })
}
extern "C" fn slider(_: u32, _: *const c_char, _: *const c_char, _: f32, _: f32, _: f32, _: f32, _: SliderCallback, _: usize) -> u32 {
    0
}
extern "C" fn spawn_vehicle(_: u64, _: bool) -> bool {
    false
}
extern "C" fn spawn_ped(_: u64, _: u8) -> bool {
    false
}
extern "C" fn two_u32(_: u32, _: u32) -> bool {
    false
}
extern "C" fn weather(_: i32, _: bool) -> bool {
    false
}
extern "C" fn time(_: i32, _: i32, _: i32) -> bool {
    false
}
extern "C" fn scale(_: f32) -> bool {
    false
}
extern "C" fn rect(_: i32, _: i32, _: i32, _: i32, _: u32) {}
extern "C" fn label(_: i32, _: i32, _: *const c_char, _: u32) {}
extern "C" fn script(_: u32) -> bool {
    false
}
extern "C" fn flag(_: bool) -> bool {
    false
}
extern "C" fn none() -> bool {
    false
}
extern "C" fn feature(_: *const c_char, _: bool) -> bool {
    false
}
extern "C" fn act(_: *const c_char, _: f32) -> bool {
    false
}
extern "C" fn get_feature(_: *const c_char, _: *mut f32) -> i32 {
    -1
}
extern "C" fn act64(_: *const c_char, _: u64) -> i32 {
    -1
}
extern "C" fn caps(_: *mut u8, _: usize) -> usize {
    0
}

extern "C" fn header(_: *const c_char) -> bool {
    false
}
extern "C" fn no_header() {}

/// Menyoo's table as a host of SDK `version` with `size` bytes gives it.
fn host(version: u32, size: usize) -> &'static MenyooPluginApi {
    Box::leak(Box::new(MenyooPluginApi {
        api_version: version,
        struct_size: size as u32,
        log,
        notify,
        game_base: zero,
        lookup_rva: rva,
        safe_read: read,
        safe_write: write,
        local_ped: zero,
        current_vehicle: zero,
        get_player_pos: pos,
        teleport_player: teleport,
        register_submenu: submenu,
        add_action: action,
        add_toggle: toggle,
        add_slider: slider,
        register_child_submenu: child,
        spawn_vehicle,
        spawn_ped,
        give_item: two_u32,
        equip_wardrobe_item: two_u32,
        set_weather: weather,
        set_time: time,
        set_time_scale: scale,
        draw_overlay_rect: rect,
        draw_overlay_text: label,
        launch_script_by_hash: script,
        set_rainbomizer_traffic: flag,
        set_rainbomizer_peds: flag,
        randomize_player_outfit: none,
        set_trainer_feature: feature,
        invoke_trainer_action: act,
        get_trainer_feature: get_feature,
        invoke_trainer_action_u64: act64,
        list_trainer_capabilities: caps,
        set_custom_header_png: header,
        clear_custom_header_png: no_header,
    }))
}

fn engine() -> Engine {
    Engine::at(api::table_address()).expect("the engine's table is in this program")
}

/// The test the brief asks for: the plugin lists exactly the roster, each lead's list in the F5
/// menu's order (the lead, the main cast, the other lead, then the rest by group), so all 312
/// story characters of roster.rs once each.
#[test]
fn the_plugin_lists_exactly_the_roster_in_the_swap_menus_order() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let story: Vec<&str> = larp_protagonist_swap::story_characters().iter().map(|c| c.0).collect();
    assert_eq!(story.len(), 312);
    let plan = plan(engine());
    assert_eq!(plan.len(), 2);
    for l in &plan {
        let listed: Vec<&str> = std::iter::once(l.back.id.as_str()).chain(l.groups.iter().flat_map(|g| g.rows.iter().map(|r| r.id.as_str()))).collect();
        assert_eq!(listed, larp_protagonist_swap::lead_ids(l.lead as usize), "{}'s list in the swap menu's order", l.title);
        let rows: Vec<&Row> = l.groups.iter().flat_map(|g| g.rows.iter()).collect();
        assert_eq!(rows.len(), 312 + 1, "the 312 and the other lead");
        for id in &story {
            assert_eq!(rows.iter().filter(|r| r.id == *id).count(), 1, "{id} once for {}", l.title);
        }
        let other = ["jason", "lucia"][l.lead as usize];
        assert!(rows.iter().any(|r| r.id == other), "the other lead is offered");
        // Each row picks its own place in the list.
        assert!(rows.iter().enumerate().all(|(n, r)| r.index as usize == n + 1));
        assert_eq!(l.back.index, 0);
    }
    let names = |l: &Lead| l.groups.iter().map(|g| g.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&plan[0]), ["Main cast", "Women", "Others", "Men, experimental on Lucia"]);
    assert_eq!(names(&plan[1]), ["Main cast", "Men", "Others", "Women, experimental on Jason"]);
    assert_eq!(plan[0].groups[0].rows.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(), ["Vicki", "Mandy", "Bae-Luxe", "Roxy", "Jason"]);
    assert!(plan[0].groups[3].rows[0].help.contains("Experimental"));
}

/// Registered in a made-up Menyoo: one submenu, a child per lead with a child per group, a row
/// per character, the "Back to" rows; a row picked while the engine is not running (no hooks in
/// a test) says why and changes nothing.
#[test]
fn the_menu_is_registered_and_a_pick_without_the_engine_says_why() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    *SEEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Seen::default());
    let ctx = unsafe { PluginContext::from_raw(host(5, menyoo_plugin_sdk::MENYOO_PLUGIN_API_V5_SIZE)) }.unwrap();
    let menu = ctx.register_submenu(TITLE, "test").unwrap();
    let rows = build(ctx, menu, engine());
    assert_eq!(rows, 2 * 313);
    let (menus, actions) = with(|w| (w.menus.clone(), w.actions.clone()));
    assert_eq!(menus[0].2, TITLE);
    let leads: Vec<&(u32, u32, String)> = menus.iter().filter(|m| m.1 == menus[0].0).collect();
    assert_eq!(leads.iter().map(|m| m.2.as_str()).collect::<Vec<_>>(), ["Lucia plays as ...", "Jason plays as ..."]);
    assert_eq!(menus.len(), 1 + 2 + 8, "a submenu per group");
    assert_eq!(actions.len(), 2 * 314 + 1);
    assert_eq!(actions.last().unwrap().1, "Back to themselves");
    assert_eq!(actions.iter().filter(|a| a.0 == leads[0].0).map(|a| a.1.as_str()).collect::<Vec<_>>(), ["Back to herself"]);
    let main = menus.iter().find(|m| m.1 == leads[1].0 && m.2 == "Main cast").unwrap();
    assert_eq!(actions.iter().filter(|a| a.0 == main.0).map(|a| a.1.as_str()).collect::<Vec<_>>(), ["Cal", "Boobie Ike", "Dre'Quan", "Raul", "Brian Heder", "Lucia"]);
    // Pick Vicki for Lucia: the engine is not running here.
    let vicki = actions.iter().find(|a| a.1 == "Vicki").unwrap();
    let cb: ActionCallback = unsafe { std::mem::transmute::<usize, ActionCallback>(vicki.2) };
    cb(vicki.3);
    assert_eq!(with(|w| w.toasts.last().cloned()), Some((TITLE.to_owned(), "Not available".to_owned())));
    assert_eq!((api::TABLE.current)(0), 0, "nothing chosen");
    menyoo_plugin_sdk::__private::shutdown_entry(None);
}

/// A host without child submenus (SDK v1) gets one flat list with the lead in each label.
#[test]
fn a_host_without_child_submenus_gets_a_flat_list() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    *SEEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Seen::default());
    let ctx = unsafe { PluginContext::from_raw(host(1, menyoo_plugin_sdk::MENYOO_PLUGIN_API_V1_SIZE)) }.unwrap();
    let menu = ctx.register_submenu(TITLE, "test").unwrap();
    assert_eq!(build(ctx, menu, engine()), 2 * 313);
    let (menus, actions) = with(|w| (w.menus.clone(), w.actions.clone()));
    assert_eq!(menus.len(), 1);
    assert!(actions.iter().all(|a| a.0 == menus[0].0));
    assert!(actions.iter().any(|a| a.1 == "Lucia: Vicki") && actions.iter().any(|a| a.1 == "Jason: Back to himself"));
    menyoo_plugin_sdk::__private::shutdown_entry(None);
}

/// Only the engine's own table, in the game's program, is taken.
#[test]
fn only_the_engines_table_in_the_program_is_taken() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    // Not in the program: a table on the heap, even with the right bytes.
    let copy: &'static mut [usize; 16] = Box::leak(Box::new([0usize; 16]));
    unsafe { std::ptr::copy_nonoverlapping(&api::TABLE as *const _ as *const u8, copy.as_mut_ptr() as *mut u8, std::mem::size_of::<SwapTable>()) };
    assert!(Engine::at(copy.as_ptr() as usize).unwrap_err().contains("not in the game's program"));
    // In the program but not a table.
    static NOT_A_TABLE: [usize; 16] = [7; 16];
    assert!(Engine::at(NOT_A_TABLE.as_ptr() as usize).unwrap_err().contains("no swap table"));
    assert!(Engine::at(0).is_err() && Engine::at(api::table_address() + 1).is_err());
    // The environment's value: set by the game before Menyoo loads.
    unsafe { std::env::set_var(api::ENV, "nonsense") };
    assert!(Engine::find().is_err());
    unsafe { std::env::set_var(api::ENV, api::env_value()) };
    assert_eq!(Engine::find().unwrap().address(), api::table_address());
    unsafe { std::env::remove_var(api::ENV) };
    assert!(Engine::find().unwrap_err().contains("not set"));
}

// ------------------------------------------------------------------ the Mods submenu

/// A made-up game's list of mods: (id, name, live), and what was switched.
const MADE_UP: [(&str, &str, bool); 3] = [("money-menu\0", "Money menu\0", true), ("swap-engine\0", "Protagonist Swap engine\0", true), ("file:Trainer.asi\0", "Trainer.asi\0", false)];
static ON: Mutex<[bool; 3]> = Mutex::new([true, true, false]);

fn made_up_text(i: u32, f: impl Fn(&(&'static str, &'static str, bool)) -> &'static str) -> *const c_char {
    MADE_UP.get(i as usize).map_or(std::ptr::null(), |m| f(m).as_ptr() as *const c_char)
}
extern "C" fn m_count() -> u32 {
    3
}
extern "C" fn m_id(i: u32) -> *const c_char {
    made_up_text(i, |m| m.0)
}
extern "C" fn m_name(i: u32) -> *const c_char {
    made_up_text(i, |m| m.1)
}
extern "C" fn m_description(i: u32) -> *const c_char {
    made_up_text(i, |m| if m.2 { "A switch. Live: a change takes effect now.\0" } else { "A switch. A change counts at the next start of the game.\0" })
}
extern "C" fn m_is_on(i: u32) -> i32 {
    ON.lock().unwrap().get(i as usize).map_or(-1, |&on| i32::from(on))
}
extern "C" fn m_live(i: u32) -> i32 {
    MADE_UP.get(i as usize).map_or(0, |m| i32::from(m.2))
}
extern "C" fn m_set_on(i: u32, on: i32) -> i32 {
    let mut g = ON.lock().unwrap();
    let Some(slot) = g.get_mut(i as usize) else { return mods_api::BAD_ARG };
    *slot = on != 0;
    if MADE_UP[i as usize].2 { mods_api::NOW } else { mods_api::NEXT_START }
}

static MADE_UP_TABLE: ModsTable = ModsTable {
    magic: mods_api::MAGIC,
    version: mods_api::VERSION,
    size: std::mem::size_of::<ModsTable>() as u32,
    count: m_count,
    id: m_id,
    name: m_name,
    description: m_description,
    is_on: m_is_on,
    set_on: m_set_on,
    live: m_live,
};

/// The Mods submenu: a switch per mod of the game's list with its state now, "(live)" on the live
/// ones, and each switch's toast says whether it counts now or at the next start.
#[test]
fn the_mods_submenu_has_a_switch_per_mod_with_its_state() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    *SEEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Seen::default());
    let ctx = unsafe { PluginContext::from_raw(host(5, menyoo_plugin_sdk::MENYOO_PLUGIN_API_V5_SIZE)) }.unwrap();
    let menu = ctx.register_submenu(MODS_TITLE, "test").unwrap();
    let m = Mods::at(&MADE_UP_TABLE as *const ModsTable as usize).unwrap();
    assert_eq!(build_mods(ctx, menu, m), 3);
    let toggles = with(|w| w.toggles.clone());
    let rows: Vec<(&str, bool)> = toggles.iter().map(|t| (t.1.as_str(), t.3)).collect();
    assert_eq!(rows, [("Money menu (live)", true), ("Protagonist Swap engine (live)", true), ("Trainer.asi", false)]);
    assert!(toggles.iter().all(|t| t.0 == menu.id()));
    assert!(toggles[2].2.contains("next start"));
    let flip = |n: usize, on: bool| {
        let cb: ToggleCallback = unsafe { std::mem::transmute::<usize, ToggleCallback>(toggles[n].4) };
        cb(on, toggles[n].5);
        with(|w| (w.toasts.last().cloned().unwrap(), w.bodies.last().cloned().unwrap()))
    };
    // the swap engine off: live, the toast says now
    let ((title, what), more) = flip(1, false);
    assert_eq!((title.as_str(), what.as_str()), (MODS_TITLE, "Protagonist Swap engine off"));
    assert!(more.starts_with("Now"), "{more}");
    assert!(!ON.lock().unwrap()[1]);
    // a folder mod on: at the next start
    let ((_, what), more) = flip(2, true);
    assert_eq!(what, "Trainer.asi on");
    assert!(more.contains("next start"), "{more}");
    assert!(ON.lock().unwrap()[2]);
    assert_eq!(mod_said(mods_api::NOT_SAVED, &mod_rows(m)[0], true).0, "Not changed");
    menyoo_plugin_sdk::__private::shutdown_entry(None);
}

/// Only a mods table in the game's program is taken, and an empty list says where mods go.
#[test]
fn only_a_mods_table_in_the_program_is_taken() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let copy: &'static mut [usize; 16] = Box::leak(Box::new([0usize; 16]));
    unsafe { std::ptr::copy_nonoverlapping(&MADE_UP_TABLE as *const _ as *const u8, copy.as_mut_ptr() as *mut u8, std::mem::size_of::<ModsTable>()) };
    assert!(Mods::at(copy.as_ptr() as usize).unwrap_err().contains("not in the game's program"));
    assert!(Mods::at(&api::TABLE as *const _ as usize).unwrap_err().contains("no mods table"), "the swap table is not the mods table");
    unsafe { std::env::remove_var(mods_api::ENV) };
    assert!(Mods::find().unwrap_err().contains("not set"));
    unsafe { std::env::set_var(mods_api::ENV, format!("{:#x}", &MADE_UP_TABLE as *const ModsTable as usize)) };
    assert_eq!(Mods::find().unwrap().count(), 3);
    unsafe { std::env::remove_var(mods_api::ENV) };
}
