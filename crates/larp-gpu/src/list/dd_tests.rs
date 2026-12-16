//! The drain diet's place on a title list (`crate::draindiet`): every
//! method is classed, every entry point announces itself as its class, the
//! accessor guard cuts, and with the switch unset a list has no tracker.

use std::ptr::null;

use super::{
    ALLOCATOR_IIDS, CLASSES, Class, DD_HOST, LIST_IIDS, List, METHODS, MORE_METHODS, NEWER_METHODS, S_OK, This, announce,
    barrier_groups, class, close, create_allocator, execute_indirect, host_list, new_list, reset, reset_x,
    set_pipeline, state, sync_wait, with_recording, with_state,
};
use crate::draindiet::glue::Root;
use crate::draindiet::{CutKind, Mode, NowWhy, force};

/// The slots the three method tables fill.
fn method_slots() -> Vec<usize> {
    METHODS.iter().chain(&MORE_METHODS).chain(&NEWER_METHODS).map(|m| m.0).collect()
}

#[test]
fn every_method_of_the_list_has_one_class() {
    let slots = method_slots();
    for &slot in &slots {
        assert_eq!(CLASSES.iter().filter(|c| c.0 == slot).count(), 1, "slot {slot}");
        // (`class` panics for a slot without one.)
        let _ = class(slot);
    }
    // No class of a method that is gone, and none twice.
    assert_eq!(CLASSES.len(), slots.len());
    for c in &CLASSES {
        assert!(slots.contains(&c.0), "slot {}", c.0);
    }
    // The tables' own numbering names no slot twice.
    for (i, slot) in slots.iter().enumerate() {
        assert!(!slots[..i].contains(slot), "slot {slot}");
    }
}

#[test]
fn every_entry_point_announces_itself_as_its_slots_class() {
    // Read from the source: each method's function, by its name in the
    // tables, has the hook with its own slot's number. Only methods that
    // never reach the host list go without one.
    const QUIET: [&str; 6] = ["list_query", "list_release", "parent_device", "list_type", "ignored_state", "driver_hint"];
    let source = include_str!("../list.rs");
    let tables = &source[source.find("const METHODS:").unwrap()..source.find("const fn list_table").unwrap()];
    let mut seen = 0;
    for line in tables.lines() {
        let Some((slot, rest)) = line.trim().strip_prefix('(').and_then(|l| l.split_once(", ")) else { continue };
        let (Ok(slot), Some((path, _))) = (slot.parse::<usize>(), rest.split_once(" as *const ())")) else { continue };
        let name = path.rsplit("::").next().unwrap();
        seen += 1;
        if QUIET.contains(&name) {
            assert_eq!(class(slot), Class::State, "{name}");
            continue;
        }
        let start = source.find(&format!("extern \"system\" fn {name}(")).unwrap_or_else(|| panic!("{name} not found"));
        let body = &source[start..];
        let body = &body[..body.find("\n}\n").unwrap()];
        let hook = format!("announce(this, const {{ class({slot}) }});");
        let hook_in_state = format!("super::announce(this, const {{ super::class({slot}) }});");
        // (A function's first statement: before anything can reach the
        // host list.)
        let first = body[body.find("{\n").unwrap() + 2..].lines().next().unwrap().trim();
        assert!(
            first == format!("let _dd = {hook}") || first == format!("let _dd = {hook_in_state}"),
            "{name} (slot {slot}) begins with {first:?}"
        );
    }
    assert_eq!(seen, method_slots().len());
}

#[test]
fn the_classes_say_what_the_tracker_needs() {
    use crate::draindiet::Kind;
    assert_eq!(class(12), Class::Work(Kind::Draw));
    assert_eq!(class(14), Class::Work(Kind::Compute));
    assert_eq!(class(59), Class::Work(Kind::Indirect));
    assert_eq!(class(127), Class::Work(Kind::Mesh));
    assert_eq!(class(60), Class::Work(Kind::Copy));
    assert_eq!(class(52), Class::Work(Kind::Clear));
    assert_eq!(class(146), Class::Groups);
    assert_eq!(class(130), Class::Now(NowWhy::Sync));
    assert_eq!(class(26), Class::Now(NowWhy::Legacy));
    assert_eq!(class(72), Class::Cut(CutKind::Wait));
    assert_eq!(class(9), Class::Close);
    assert_eq!(class(137), Class::Reset);
    // Nothing that records is taken for state: the methods classed as
    // state are the draw state's setters and the ones that record nothing.
    let work = CLASSES.iter().filter(|c| matches!(c.1, Class::Work(_))).count();
    let state = CLASSES.iter().filter(|c| c.1 == Class::State).count();
    assert_eq!((work, state), (16, 35));
}

/// A title list with no host list (whatever the test process has made),
/// released when it goes. (A draw or dispatch through the list's entry
/// points asks for the host once, for the size of the card
/// (`defer::seg_draws`): a test here may make the process's device.)
struct Guest(This);

impl Guest {
    fn new() -> Guest {
        let mut allocator = null();
        assert_eq!(create_allocator(null(), 0, &ALLOCATOR_IIDS[0], &mut allocator), S_OK);
        let mut list = null();
        assert_eq!(new_list(0, allocator, null(), &LIST_IIDS[0], &mut list), S_OK);
        // SAFETY: just made, ours alone.
        unsafe { &mut *list.cast_mut().cast::<List>() }.host = None;
        crate::object::release_boxed::<super::Allocator>(allocator);
        Guest(list)
    }

    fn list(&self) -> &mut List {
        // SAFETY: the test's own list, used by its thread alone.
        unsafe { &mut *self.0.cast_mut().cast::<List>() }
    }

    fn owed(&self) -> usize {
        self.list().dd.as_deref().expect("a tracker").owed()
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        crate::object::release_boxed::<List>(self.0);
    }
}

/// One buffer entry the host is given (compute sync, unordered access to
/// shader resource), as the title's groups.
fn with_buffer_call(f: impl FnOnce(u32, *const u8)) {
    let record: [u64; 5] = [0x80 | 0x80 << 32, 0x10 | 0x80 << 32, 0x1000, 0, u64::MAX];
    let group: [u64; 2] = [2 | 1 << 32, record.as_ptr() as u64];
    f(1, group.as_ptr().cast());
}

#[test]
fn with_the_switch_unset_a_list_has_no_tracker_and_nothing_is_followed() {
    let _off = force(Mode::Off);
    let guest = Guest::new();
    assert!(guest.list().dd.is_none());
    with_buffer_call(|count, groups| barrier_groups(guest.0, count, groups));
    state::draw(guest.0, 3, 1, 0, 0);
    sync_wait(guest.0, 0, 0, 0, 0);
    assert!(host_list(guest.0).is_none());
    with_state(guest.0, |_, _| unreachable!("no host list"));
    assert_eq!(close(guest.0), S_OK);
    assert!(guest.list().dd.is_none());
    // The hook gives back a guard of nothing.
    assert!(announce(guest.0, class(12)).0.is_null());
}

#[test]
fn a_buffer_only_call_is_owed_until_the_next_command() {
    for mode in [Mode::Count, Mode::On] {
        let _on = force(mode);
        let guest = Guest::new();
        assert_eq!(guest.owed(), 0);
        with_buffer_call(|count, groups| barrier_groups(guest.0, count, groups));
        with_buffer_call(|count, groups| barrier_groups(guest.0, count, groups));
        assert_eq!(guest.owed(), 2);
        // State does not send it.
        state::topology(guest.0, 4);
        state::compute_table(guest.0, 0, 0);
        assert_eq!(guest.owed(), 2);
        // A command does: blind, it meets everything before the call.
        state::dispatch(guest.0, 1, 1, 1);
        assert_eq!(guest.owed(), 0);
        // So does the pipeline sync, a wait and the close.
        with_buffer_call(|count, groups| barrier_groups(guest.0, count, groups));
        sync_wait(guest.0, 0, 0, 0, 0);
        assert_eq!(guest.owed(), 0);
        with_buffer_call(|count, groups| barrier_groups(guest.0, count, groups));
        drop(announce(guest.0, class(72)));
        assert_eq!(guest.owed(), 0);
        with_buffer_call(|count, groups| barrier_groups(guest.0, count, groups));
        assert_eq!(guest.owed(), 1);
        assert_eq!(close(guest.0), S_OK);
        assert_eq!(guest.owed(), 0);
        // A call of no groups is no call.
        barrier_groups(guest.0, 0, null());
        assert_eq!(guest.owed(), 0);
    }
}

#[test]
fn the_host_list_reached_unannounced_cuts() {
    let _on = force(Mode::Count);
    let guest = Guest::new();
    let owe = || with_buffer_call(|count, groups| barrier_groups(guest.0, count, groups));
    // From an entry point that announced itself: nothing.
    owe();
    {
        let _dd = announce(guest.0, Class::State);
        let _ = host_list(guest.0);
        with_state(guest.0, |_, _| {});
        // (An entry point that calls another.)
        let _inner = announce(guest.0, Class::State);
        let _ = host_list(guest.0);
    }
    assert_eq!(guest.owed(), 1);
    // From anywhere else, through each accessor: a cut.
    let _ = host_list(guest.0);
    assert_eq!(guest.owed(), 0);
    owe();
    with_state(guest.0, |_, _| {});
    assert_eq!(guest.owed(), 0);
    owe();
    let _ = with_recording(guest.0, |_, _| {});
    assert_eq!(guest.owed(), 0);
    // A closed list is reached by its submission: no cut. (The call owed
    // here is one the tracker is given by hand: a closed list gets none.)
    assert_eq!(close(guest.0), S_OK);
    guest.list().dd.as_deref_mut().unwrap().barrier(crate::draindiet::CallClass::BufferOnly, &[crate::draindiet::Tuple::FULL]);
    let _ = host_list(guest.0);
    assert_eq!(guest.owed(), 1);
    // Reset, it is open again.
    drop(announce(guest.0, class(10)));
    assert_eq!(guest.owed(), 0, "a reset list owes nothing");
    owe();
    let _ = host_list(guest.0);
    assert_eq!(guest.owed(), 0);
}

/// What the title sets on a list for its dispatches, through the title's
/// entry points (no handle and no address is looked into).
fn set_some(list: This) {
    set_pipeline(list, null());
    state::compute_table(list, 3, 0x5000);
    state::compute_view(list, 1, 0x10_0000);
    state::compute_srv(list, 2, 0x20_0000);
    state::compute_uav(list, 4, 0x30_0000);
}

#[test]
fn with_the_switch_unset_the_hooks_of_the_state_and_of_indirect_executions_do_nothing() {
    let _off = force(Mode::Off);
    let guest = Guest::new();
    set_some(guest.0);
    execute_indirect(guest.0, null(), 1, null(), 0, null(), 0);
    state::dispatch(guest.0, 1, 1, 1);
    // No tracker, so no shadow of what was set: nothing to fill.
    assert!(guest.list().dd.is_none());
    let mut allocator = null();
    assert_eq!(create_allocator(null(), 0, &ALLOCATOR_IIDS[0], &mut allocator), S_OK);
    assert_eq!(reset(guest.0, allocator, null()), S_OK);
    assert!(guest.list().dd.is_none());
    crate::object::release_boxed::<super::Allocator>(allocator);
}

#[test]
fn the_shadow_is_fed_by_the_titles_entry_points_and_emptied_by_the_reset() {
    for mode in [Mode::Count, Mode::On] {
        let _on = force(mode);
        let guest = Guest::new();
        let shadow = || &guest.list().dd.as_deref().expect("a tracker").shadow;
        assert!(shadow().is_empty());
        set_some(guest.0);
        assert_eq!(shadow().root(3), Root::Table(0x5000));
        assert_eq!(shadow().root(1), Root::View(0x10_0000, 0));
        // (No size from the engine in a test: its setter is not hooked.)
        assert_eq!(shadow().root(2), Root::View(0x20_0000, 0));
        assert_eq!(shadow().root(4), Root::View(0x30_0000, 0));
        assert_eq!(shadow().root(0), Root::None);
        // The graphics side's roots are not the dispatches'.
        state::graphics_table(guest.0, 0, 0x6000);
        state::graphics_view(guest.0, 5, 0x40_0000);
        assert_eq!((shadow().root(0), shadow().root(5)), (Root::None, Root::None));
        // A table set again replaces; the close keeps what was set.
        state::compute_table(guest.0, 3, 0x5400);
        assert_eq!(shadow().root(3), Root::Table(0x5400));
        assert_eq!(close(guest.0), S_OK);
        assert_eq!(shadow().root(3), Root::Table(0x5400));
        // Both resets empty it.
        let mut allocator = null();
        assert_eq!(create_allocator(null(), 0, &ALLOCATOR_IIDS[0], &mut allocator), S_OK);
        assert_eq!(reset(guest.0, allocator, null()), S_OK);
        assert!(shadow().is_empty());
        set_some(guest.0);
        assert!(!shadow().is_empty());
        assert_eq!(reset_x(guest.0, allocator, null(), 0), S_OK);
        assert!(shadow().is_empty());
        // A reset the list refuses still forgets (more careful, not less).
        set_some(guest.0);
        assert_ne!(reset(guest.0, null(), null()), S_OK);
        assert!(shadow().is_empty());
        crate::object::release_boxed::<super::Allocator>(allocator);
    }
}

#[test]
fn a_dispatch_without_a_host_pipeline_and_an_indirect_execution_not_of_a_dispatch_are_blind() {
    let _on = force(Mode::Count);
    let guest = Guest::new();
    let owe = || with_buffer_call(|count, groups| barrier_groups(guest.0, count, groups));
    set_some(guest.0);
    owe();
    state::dispatch(guest.0, 1, 1, 1);
    assert_eq!(guest.owed(), 0);
    owe();
    super::dispatch_x(guest.0, 1, 1, 1, 0);
    assert_eq!(guest.owed(), 0);
    // (No signature: nothing is executed, and the tracker is the more
    // careful for it.)
    owe();
    execute_indirect(guest.0, null(), 1, null(), 0, null(), 0);
    assert_eq!(guest.owed(), 0);
}

#[test]
fn the_entry_points_that_feed_the_glue_have_their_hooks() {
    // Read from the source, as the classes' hooks are: each setter of what
    // a dispatch uses feeds the shadow behind the mode check, and the
    // indirect execution says what it executes right after it announces
    // itself.
    let source = include_str!("../list.rs");
    let body = |name: &str| {
        let start = source.find(&format!("extern \"system\" fn {name}(")).unwrap_or_else(|| panic!("{name} not found"));
        let body = &source[start..];
        &body[..body.find("\n}\n").or_else(|| body.find("\n    }\n")).unwrap()]
    };
    for (name, feed) in [
        ("reset", "fed(this, |shadow| shadow.reset(pipeline as usize));"),
        ("set_pipeline", "fed(this, |shadow| shadow.set_pipeline(pipeline as usize));"),
        ("compute_table", "super::fed(this, |shadow| shadow.set_table(slot, handle));"),
        ("compute_view", "super::fed(this, |shadow| shadow.set_view(slot, address, 0));"),
        ("compute_srv", "super::fed(this, |shadow| shadow.set_view(slot, address, size));"),
        ("compute_uav", "super::fed(this, |shadow| shadow.set_view(slot, address, size));"),
    ] {
        let body = body(name);
        let at = body.find(feed).unwrap_or_else(|| panic!("{name} does not feed the shadow"));
        let before: Vec<&str> = body[..at].lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        assert_eq!(before.last(), Some(&"if crate::draindiet::on() {"), "{name}");
        // Before anything is kept for a later recording, and before the
        // draw state is told.
        for later in ["defer::", "with_state("] {
            assert!(body.find(later).is_none_or(|l| l > at), "{name}: {later} comes first");
        }
    }
    let lines: Vec<&str> = body("execute_indirect").lines().map(str::trim).collect();
    let at = lines.iter().position(|l| *l == "let _dd = announce(this, const { class(59) });").unwrap();
    assert_eq!(
        lines[at + 1..at + 4],
        [
            "if crate::draindiet::on() {",
            "indirect_seen(this, signature, max, arguments, offset, count, count_offset);",
            "}"
        ]
    );
    // The graphics side's setters and the targets feed it the same way.
    for (name, feed) in [
        ("graphics_table", "super::fed(this, |shadow| shadow.set_graphics_table(slot, handle));"),
        ("graphics_view", "super::fed(this, |shadow| shadow.set_graphics_view(slot, address, 0));"),
        ("graphics_srv", "super::fed(this, |shadow| shadow.set_graphics_view(slot, address, size));"),
        ("graphics_uav", "super::fed(this, |shadow| shadow.set_graphics_view(slot, address, size));"),
        ("targets", "super::targets_seen(this, handles, depth);"),
    ] {
        let body = body(name);
        let at = body.find(feed).unwrap_or_else(|| panic!("{name} does not feed the shadow"));
        let before: Vec<&str> = body[..at].lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        assert_eq!(before.last(), Some(&"if crate::draindiet::on() {"), "{name}");
        for later in ["defer::", "with_state("] {
            assert!(body.find(later).is_none_or(|l| l > at), "{name}: {later} comes first");
        }
    }
    // Every command that says what it touches with a second hook has that
    // hook right behind its announcement, behind the mode check.
    for (name, slot, hook) in [
        ("copy_buffer_region", 15, "copy_seen(this, crate::draindiet::Kind::Copy, copy_side(dst, Some((dst_offset, len))), copy_side(src, Some((src_offset, len))));"),
        ("copy_resource", 17, "copy_seen(this, crate::draindiet::Kind::Copy, copy_side(dst, None), copy_side(src, None));"),
        ("copy_texture_region", 16, "texture_copy_seen(this, dst, src);"),
        ("resolve", 19, "copy_seen(this, crate::draindiet::Kind::Other, copy_side(dst, None), copy_side(src, None));"),
        ("clear_rtv", 52, "clear_seen(this, crate::descriptor::rtv_record(handle));"),
        ("clear_dsv", 51, "clear_seen(this, crate::descriptor::dsv_record(handle));"),
    ] {
        let lines: Vec<&str> = body(name).lines().map(str::trim).collect();
        let announced = format!("let _dd = announce(this, const {{ class({slot}) }});");
        let at = lines.iter().position(|l| *l == announced).unwrap_or_else(|| panic!("{name}"));
        assert_eq!(lines[at + 1..at + 4], ["if crate::draindiet::on() {", hook, "}"], "{name}");
    }
    let lines: Vec<&str> = body("copy_memory").lines().map(str::trim).collect();
    let at = lines.iter().position(|l| *l == "let _dd = announce(this, const { class(60) });").unwrap();
    assert_eq!(lines[at + 1], "if crate::draindiet::on() {");
    assert_eq!(lines[at + 4], "copy_seen(this, crate::draindiet::Kind::Copy, side(dst), side(src));");
    // The classes that wait for a second hook are these seven and the two
    // that only call one of them (the copies' console forms): a draw and a
    // dispatch are told at their announcement.
    use crate::draindiet::Kind;
    let waiting: Vec<usize> = CLASSES
        .iter()
        .filter(|c| matches!(c.1, Class::Work(Kind::Indirect | Kind::Copy | Kind::Clear | Kind::Other)))
        .map(|c| c.0)
        .collect();
    assert_eq!(waiting, [15, 16, 17, 19, 51, 52, 59, 60, 83, 84]);
    for (name, inner) in [("copy_resource_x", "copy_resource(this, dst, src);"), ("copy_texture_region_x", "copy_texture_region(this, dst, x, y, z, src, source_box);")] {
        assert!(body(name).contains(inner), "{name}");
    }
}

#[test]
fn the_list_is_cut_into_parts_only_by_entry_points_that_cut() {
    // Read from the source: a title list's host list is closed and
    // replaced only at a wait for a memory value and at a bottom-of-pipe
    // write, and those are reached only from the four entry points classed
    // as cuts.
    let source = include_str!("../list.rs");
    let calls = |call: &str| source.matches(call).count();
    assert_eq!(calls("\n    cut(this, wait);"), 1);
    assert_eq!(calls(" cut(this, "), 1);
    assert_eq!(calls("end_at_write(this, address, what, bytes);"), 1);
    assert_eq!(calls("end_at_write(this, "), 1);
    assert_eq!(calls("    wait_for(this, address, comparison, "), 2);
    assert_eq!(calls("wait_for(this, "), 2, "the two entry points");
    assert_eq!(calls("write_value(this, address, "), 2, "the two entry points");
    for (function, slots) in [("wait_value", "class(71)"), ("wait_value64", "class(72)"), ("write32", "class(69)"), ("write64", "class(70)")] {
        let start = source.find(&format!("extern \"system\" fn {function}(")).unwrap();
        let body = &source[start..start + source[start..].find("\n}\n").unwrap()];
        assert!(body.contains(slots), "{function}");
        assert!(body.contains("wait_for(this, ") || body.contains("write_value(this, address, "), "{function}");
    }
    for slot in [69, 70] {
        assert_eq!(class(slot), Class::Cut(CutKind::Write));
    }
    for slot in [71, 72] {
        assert_eq!(class(slot), Class::Cut(CutKind::Wait));
    }
    for slot in [28, 29, 30] {
        assert_eq!(class(slot), Class::Cut(CutKind::Query));
    }
    // (A list being cut into pieces for a recording by other threads is
    // no cut: the pieces replay what the title's thread decided.)
    let fresh = source.matches("fresh_list()").count();
    assert_eq!(fresh, 3, "its definition, the wait's and the write's");
}

/// A target view's record as `crate::descriptor` keeps it at a handle: its
/// tag, then the title's texture.
fn target_view(depth: bool, texture: usize) -> Box<[u64; 5]> {
    let tag = u32::from_le_bytes(if depth { *b"vDSV" } else { *b"vRTV" });
    Box::new([u64::from(tag), texture as u64, 0, 0, 0])
}

#[test]
fn the_graphics_roots_and_the_targets_are_fed_by_the_titles_entry_points() {
    use crate::draindiet::model::{Acc, Res, Tex};
    let _on = force(Mode::Count);
    let guest = Guest::new();
    let shadow = || &guest.list().dd.as_deref().expect("a tracker").shadow;
    state::graphics_table(guest.0, 2, 0x6000);
    state::graphics_view(guest.0, 5, 0x40_0000);
    state::graphics_srv(guest.0, 6, 0x50_0000);
    state::graphics_uav(guest.0, 7, 0x60_0000);
    assert_eq!(shadow().graphics_root(2), Root::Table(0x6000));
    assert_eq!(shadow().graphics_root(5), Root::View(0x40_0000, 0));
    assert_eq!(shadow().graphics_root(6), Root::View(0x50_0000, 0));
    assert_eq!(shadow().graphics_root(7), Root::View(0x60_0000, 0));
    assert_eq!((shadow().root(2), shadow().root(5)), (Root::None, Root::None));
    // Two colour views and a depth view, as the title's handles.
    let (a, b, d) = (target_view(false, 0x7000), target_view(false, 0x7100), target_view(true, 0x7200));
    let handles = [a.as_ptr() as u64, b.as_ptr() as u64];
    let depth = d.as_ptr() as u64;
    state::targets(guest.0, 2, handles.as_ptr(), 0, &depth);
    let target = |t| Acc::write(Res::Texture(t, Tex::Target));
    assert_eq!(shadow().target_accs(), [target(0x7000), target(0x7100), target(0x7200)]);
    // No depth, and a colour handle that is none.
    let handles = [0, b.as_ptr() as u64];
    state::targets(guest.0, 2, handles.as_ptr(), 0, null());
    assert_eq!(shadow().target_accs(), [target(0x7100)]);
    // A handle with no view recorded behind it (here: a depth view's
    // record given as a colour handle): what is drawn into is not known.
    let handles = [d.as_ptr() as u64];
    state::targets(guest.0, 1, handles.as_ptr(), 0, null());
    assert_eq!(shadow().target_accs(), [Acc::write(Res::All)]);
    // No target.
    state::targets(guest.0, 0, null(), 0, null());
    assert!(shadow().target_accs().is_empty());
    // The clears through the same handles: of a bound target as a target.
    let owe = || with_buffer_call(|count, groups| barrier_groups(guest.0, count, groups));
    sync_wait(guest.0, 0, 0, 0, 0);
    let handles = [a.as_ptr() as u64];
    state::targets(guest.0, 1, handles.as_ptr(), 0, &depth);
    let colour = [0f32; 4];
    super::clear_rtv(guest.0, handles[0], &colour, 0, null());
    owe();
    super::clear_rtv(guest.0, handles[0], &colour, 0, null());
    super::clear_dsv(guest.0, depth, 1, 1.0, 0, 0, null());
    assert_eq!(guest.owed(), 1, "clears of bound targets pass a call owed between them");
    // Of a texture that is not bound: written in a plain layout, which
    // the clear before... does not meet either (another texture).
    super::clear_rtv(guest.0, b.as_ptr() as u64, &colour, 0, null());
    assert_eq!(guest.owed(), 1);
    // Bound now, the write in a plain layout is before the owed call: a
    // clear of it as a target meets it.
    owe();
    let handles = [b.as_ptr() as u64];
    state::targets(guest.0, 1, handles.as_ptr(), 0, null());
    super::clear_rtv(guest.0, handles[0], &colour, 0, null());
    assert_eq!(guest.owed(), 0);
    // A clear through a handle with no view clears nothing.
    owe();
    super::clear_rtv(guest.0, 0, &colour, 0, null());
    super::clear_dsv(guest.0, handles[0], 1, 1.0, 0, 0, null());
    assert_eq!(guest.owed(), 1);
}

#[test]
fn the_titles_copies_say_what_they_copy() {
    let _on = force(Mode::Count);
    let guest = Guest::new();
    let owe = || with_buffer_call(|count, groups| barrier_groups(guest.0, count, groups));
    // Past the history.
    sync_wait(guest.0, 0, 0, 0, 0);
    // Memory to memory: exact ranges of title memory. (No host list: the
    // copies record nothing, and nothing is read at the addresses.)
    super::copy_memory(guest.0, 0x7_1000_0000, 0x7_2000_0000, 0x100, 0);
    owe();
    super::copy_memory(guest.0, 0x7_3000_0000, 0x7_4000_0000, 0x100, 0);
    assert_eq!(guest.owed(), 1, "a copy between other ranges passes the call");
    super::copy_memory(guest.0, 0x7_5000_0000, 0x7_1000_0080, 0x100, 0);
    assert_eq!(guest.owed(), 0, "a copy out of what the first wrote does not");
    // A copy with no resource on a side is blind, in each form; so is a
    // resolve.
    for copy in 0..6 {
        owe();
        match copy {
            0 => super::copy_buffer_region(guest.0, null(), 0, null(), 0, 16),
            1 => super::copy_resource(guest.0, null(), null()),
            2 => super::copy_resource_x(guest.0, null(), null(), 0),
            3 => super::copy_texture_region(guest.0, null(), 0, 0, 0, null(), null()),
            4 => super::copy_texture_region_x(guest.0, null(), 0, 0, 0, null(), null(), 0),
            _ => super::resolve(guest.0, null(), 0, null(), 0, 0),
        }
        assert_eq!(guest.owed(), 0, "copy {copy}");
    }
    // Each said what it copies: none was taken as blind at its return.
    assert_eq!(guest.list().dd.as_deref().unwrap().untold_count(), 0);
}

#[test]
fn with_the_switch_unset_the_hooks_of_draws_copies_and_clears_do_nothing() {
    let _off = force(Mode::Off);
    let guest = Guest::new();
    let (a, d) = (target_view(false, 0x7000), target_view(true, 0x7200));
    let handles = [a.as_ptr() as u64];
    let depth = d.as_ptr() as u64;
    state::graphics_table(guest.0, 2, 0x6000);
    state::graphics_view(guest.0, 5, 0x40_0000);
    state::graphics_srv(guest.0, 6, 0x50_0000);
    state::graphics_uav(guest.0, 7, 0x60_0000);
    state::targets(guest.0, 1, handles.as_ptr(), 0, &depth);
    state::draw(guest.0, 3, 1, 0, 0);
    state::draw_indexed(guest.0, 3, 1, 0, 0, 0);
    state::dispatch_mesh(guest.0, 1, 1, 1);
    let colour = [0f32; 4];
    super::clear_rtv(guest.0, handles[0], &colour, 0, null());
    super::clear_dsv(guest.0, depth, 1, 1.0, 0, 0, null());
    super::copy_memory(guest.0, 0x7_1000_0000, 0x7_2000_0000, 0x100, 0);
    super::copy_buffer_region(guest.0, null(), 0, null(), 0, 16);
    super::copy_resource(guest.0, null(), null());
    super::copy_texture_region(guest.0, null(), 0, 0, 0, null(), null());
    super::resolve(guest.0, null(), 0, null(), 0, 0);
    assert!(guest.list().dd.is_none());
}

#[test]
fn draws_through_the_entry_points_are_told_at_their_announcement() {
    let _on = force(Mode::Count);
    let guest = Guest::new();
    let owe = || with_buffer_call(|count, groups| barrier_groups(guest.0, count, groups));
    sync_wait(guest.0, 0, 0, 0, 0);
    // (No pipeline is set: each draw is blind. The first has nothing
    // before it; behind it every owed call is sent at the next draw.)
    for draw in 0..4 {
        match draw {
            0 => state::draw(guest.0, 3, 1, 0, 0),
            1 => state::draw_indexed(guest.0, 3, 1, 0, 0, 0),
            2 => state::dispatch_mesh(guest.0, 1, 1, 1),
            _ => state::dispatch_mesh_x(guest.0, 1, 0, 0, 0),
        }
        assert_eq!(guest.owed(), 0, "draw {draw}");
        owe();
        assert_eq!(guest.owed(), 1);
    }
    assert_eq!(guest.list().dd.as_deref().unwrap().untold_count(), 0);
}

// Regrouping (`LARP_DRAINDIET=1`): what is recorded for the title's
// barrier calls, and where among its commands.

type Recorded = Vec<Result<crate::barriers::OwnedGroups, &'static str>>;

/// A buffer-only call of the title's that names buffer `n`, as the
/// title's groups; `n` 0: a call with a group of no known kind, which
/// goes where the title made it.
fn with_call(n: u64, f: impl FnOnce(u32, *const u8)) {
    let record: [u64; 5] = [0x80 | 0x80 << 32, 0x10 | 0x80 << 32, 0x1000 * n, 0, u64::MAX];
    let group: [u64; 2] = [if n == 0 { 7 } else { 2 } | 1 << 32, record.as_ptr() as u64];
    f(1, group.as_ptr().cast());
}

fn call_of(n: u64) -> crate::barriers::OwnedGroups {
    let mut owned = None;
    with_call(n, |count, groups| owned = Some(crate::barriers::own_groups(count, groups)));
    owned.unwrap()
}

fn joined(calls: &[u64]) -> crate::barriers::OwnedGroups {
    let calls: Vec<_> = calls.iter().map(|&n| call_of(n)).collect();
    crate::barriers::join_groups(&calls.iter().collect::<Vec<_>>()).unwrap()
}

/// A made-up stream of the title's through the list's entry points: five
/// buffer-only calls, a call that goes now, and between them state, a
/// dispatch, the pipeline sync and the close. `mark` is told each
/// command behind its entry point. What the tracker counted and the host
/// barrier calls made, read before the close gives them away.
fn stream(list: &Guest, mark: impl Fn(&'static str)) -> (crate::draindiet::track::Counts, u32) {
    let call = |n: u64| with_call(n, |count, groups| barrier_groups(list.0, count, groups));
    call(1);
    call(2);
    state::topology(list.0, 4);
    state::compute_table(list.0, 0, 0);
    state::dispatch(list.0, 1, 1, 1);
    mark("dispatch");
    call(3);
    call(0);
    call(4);
    sync_wait(list.0, 0, 0, 0, 0);
    mark("sync");
    call(5);
    let counted = list.list().dd.as_deref().map(|dd| dd.counted()).unwrap_or_default();
    assert_eq!(close(list.0), S_OK);
    mark("close");
    counted
}

/// [`stream`] recorded the usual way, with the recording watched.
fn watched(mode: Mode) -> (Recorded, (crate::draindiet::track::Counts, u32)) {
    let _mode = force(mode);
    let list = Guest::new();
    DD_HOST.set(Some(Vec::new()));
    let counted = stream(&list, |what| DD_HOST.with_borrow_mut(|seen| seen.as_mut().unwrap().push(Err(what))));
    (DD_HOST.take().unwrap(), counted)
}

/// The title's stream as the base records it: each call where it is made.
fn base() -> Recorded {
    vec![
        Ok(call_of(1)),
        Ok(call_of(2)),
        Err("dispatch"),
        Ok(call_of(3)),
        Ok(call_of(0)),
        Ok(call_of(4)),
        Err("sync"),
        Ok(call_of(5)),
        Err("close"),
    ]
}

/// The same regrouped: the calls owed as one before the command that
/// sends them, inside the call that goes now, alone before the sync
/// (which cannot carry them) and before the close.
fn regrouped() -> Recorded {
    vec![
        Ok(joined(&[1, 2])),
        Err("dispatch"),
        Ok(joined(&[3, 0])),
        Ok(call_of(4)),
        Err("sync"),
        Ok(call_of(5)),
        Err("close"),
    ]
}

#[test]
fn with_the_switch_unset_or_counting_every_call_is_recorded_where_the_title_made_it_byte_for_byte() {
    for mode in [Mode::Off, Mode::Count] {
        let (recorded, _) = watched(mode);
        assert_eq!(recorded, base(), "{mode:?}");
    }
}

#[test]
fn regrouped_the_host_is_given_what_the_tracker_decided() {
    let (recorded, (on, real)) = watched(Mode::On);
    assert_eq!(recorded, regrouped());
    // The tracker counts the same in both modes, and as many host barrier
    // calls as were made: before the close, three of barrier groups and
    // the sync; the fourth of barrier groups is the close's.
    let (_, (count, _)) = watched(Mode::Count);
    assert_eq!(on, count);
    let calls = recorded.iter().filter(|r| r.is_ok()).count() as u32;
    assert_eq!((on.host_calls(), real, calls), (4, 4, 4));
    assert_eq!(on.calls - on.empty, 7);
    // No entry is dropped and none changes its place among the others:
    // the tuples of what is recorded are the tuples of the title's calls.
    let tuples = |recorded: &Recorded| {
        let mut all = Vec::new();
        for call in recorded.iter().flatten() {
            let mut tuples = Vec::new();
            crate::barriers::classify_owned(call, &mut tuples);
            all.extend(tuples);
        }
        all
    };
    assert_eq!(tuples(&recorded), tuples(&base()));
    assert_eq!(tuples(&recorded).len(), 6);
}

#[test]
fn both_recording_ways_are_given_the_same_calls_in_the_same_places() {
    // The calls kept for a later recording (`defer`), by what was kept.
    let kept = |mode: Mode| -> Option<Recorded> {
        let _mode = force(mode);
        let list = Guest::new();
        if !super::defer::keep_for_test(list.0) {
            return None;
        }
        // (The close would record the pieces: the stream ends before it.)
        let call = |n: u64| with_call(n, |count, groups| barrier_groups(list.0, count, groups));
        call(1);
        call(2);
        state::topology(list.0, 4);
        state::compute_table(list.0, 0, 0);
        state::dispatch(list.0, 1, 1, 1);
        call(3);
        call(0);
        call(4);
        sync_wait(list.0, 0, 0, 0, 0);
        call(5);
        // The close's hook, without its recording.
        drop(announce(list.0, class(9)));
        let mut kept = super::defer::kept_for_test(list.0);
        kept.push(Err("close"));
        Some(kept)
    };
    let Some(on) = kept(Mode::On) else {
        println!("deferred recording is off in this process: not tested");
        return;
    };
    assert_eq!(on, regrouped());
    assert_eq!(kept(Mode::Count).unwrap(), base());
    assert_eq!(kept(Mode::Off).unwrap(), base());
    assert_eq!(on, watched(Mode::On).0);
}

#[test]
fn an_unannounced_reach_records_the_calls_held_before_it() {
    let _on = force(Mode::On);
    let list = Guest::new();
    DD_HOST.set(Some(Vec::new()));
    with_call(1, |count, groups| barrier_groups(list.0, count, groups));
    with_call(2, |count, groups| barrier_groups(list.0, count, groups));
    assert_eq!(DD_HOST.with_borrow(|seen| seen.as_ref().unwrap().len()), 0);
    // From an entry point that announced itself: still held.
    {
        let _dd = announce(list.0, Class::State);
        let _ = host_list(list.0);
    }
    assert_eq!(DD_HOST.with_borrow(|seen| seen.as_ref().unwrap().len()), 0);
    // From anywhere else, through each accessor.
    let _ = host_list(list.0);
    with_call(3, |count, groups| barrier_groups(list.0, count, groups));
    with_state(list.0, |_, _| {});
    with_call(4, |count, groups| barrier_groups(list.0, count, groups));
    let _ = with_recording(list.0, |_, _| {});
    // A wait of the title's.
    with_call(5, |count, groups| barrier_groups(list.0, count, groups));
    drop(announce(list.0, class(72)));
    assert_eq!(DD_HOST.take().unwrap(), [Ok(joined(&[1, 2])), Ok(call_of(3)), Ok(call_of(4)), Ok(call_of(5))]);
    assert_eq!(list.owed(), 0);
}

#[test]
fn a_command_with_a_second_hook_records_the_calls_held_at_that_hook() {
    let _on = force(Mode::On);
    let list = Guest::new();
    DD_HOST.set(Some(Vec::new()));
    let seen = || DD_HOST.with_borrow(|seen| seen.as_ref().unwrap().len());
    // An indirect execution, a copy, a clear: each says what it touches
    // behind its announcement, and the calls held are recorded there, not
    // at the announcement and not at the return.
    with_call(1, |count, groups| barrier_groups(list.0, count, groups));
    {
        let _dd = announce(list.0, class(59));
        assert_eq!(seen(), 0);
        super::indirect_seen(list.0, null(), 1, null(), 0, null(), 0);
        assert_eq!(seen(), 1);
    }
    with_call(2, |count, groups| barrier_groups(list.0, count, groups));
    {
        let _dd = announce(list.0, class(60));
        assert_eq!(seen(), 1);
        super::copy_seen(list.0, crate::draindiet::Kind::Copy, super::copy_side(null(), None), super::copy_side(null(), None));
        assert_eq!(seen(), 2);
    }
    // One that does not say it: recorded at its return, late, and counted.
    with_call(3, |count, groups| barrier_groups(list.0, count, groups));
    {
        let _dd = announce(list.0, class(52));
        assert_eq!(seen(), 2);
    }
    assert_eq!(seen(), 3);
    assert_eq!(list.list().dd.as_deref().unwrap().untold_count(), 1);
    assert_eq!(DD_HOST.take().unwrap(), [Ok(call_of(1)), Ok(call_of(2)), Ok(call_of(3))]);
}

#[test]
fn every_hook_that_tells_the_tracker_records_the_calls_held_behind_it() {
    // Read from the source: each function that tells the tracker something
    // ends by recording what is due, and the barrier call's own hook
    // records what it decides.
    let source = include_str!("../list.rs");
    let body = |name: &str| {
        let start = source.find(&format!("fn {name}(")).unwrap_or_else(|| panic!("{name} not found"));
        &source[start..start + source[start..].find("\n}\n").unwrap()]
    };
    for name in ["announce_on", "told", "indirect_seen", "reached"] {
        assert!(body(name).contains("dd_flush(this);"), "{name}");
    }
    for name in ["copy_seen", "texture_copy_seen", "clear_seen"] {
        assert!(body(name).contains("told(this, "), "{name}");
    }
    assert!(body("groups_seen").contains("dd_record(this, call);"));
    assert!(source.contains("if count > 0 && crate::draindiet::on() && groups_seen(this, count, groups) {\n        return;\n    }"));
    // Nothing is held unless the list regroups, and only `LARP_DRAINDIET=1` does.
    assert!(body("groups_seen").contains("if !dd.regroups() {\n            return false;\n        }"));
}
