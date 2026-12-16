// SPDX-License-Identifier: GPL-3.0-or-later
//! Ported from DropItLikeItsHot `crates/larp-gpu/src/pipeline/chunks/tests.rs` (1.4.2):
//! its tests of the parts taken over (the packed position, the cells, the library file,
//! the rings, the rescan), then this tree's own.
//!
//! The chunks' arithmetic and rules, with the package's known places as
//! fixtures (gtadb.org coordinates): Jason's house about (-2351.5, -5530.0),
//! Mandy's house about (-2207.4, -5453.9), some 163 m apart.

use super::*;

const JASON: [f32; 3] = [-2351.5, -5530.0, 6.0];
const MANDY: [f32; 3] = [-2207.4, -5453.9, 6.0];

/// The ped's packed words for a world position: x and y within their 32 m
/// sector ([-32, 0]), z, then the sectors (x low, y high, signed 16-bit).
fn packed(p: [f32; 3]) -> [u32; 4] {
    let sector = |v: f32| (v / 32.0).ceil();
    let (sx, sy) = (sector(p[0]), sector(p[1]));
    let word3 = u32::from(sx as i16 as u16) | (u32::from(sy as i16 as u16) << 16);
    [
        (p[0] - sx * 32.0).to_bits(),
        (p[1] - sy * 32.0).to_bits(),
        p[2].to_bits(),
        word3,
    ]
}

#[test]
fn the_packed_position_is_sector_times_32_plus_local() {
    let words = packed(JASON);
    // Jason's house: sector (-73, -172), local (-15.5, -26.0).
    assert_eq!(
        words[3],
        u32::from(-73i16 as u16) | (u32::from(-172i16 as u16) << 16)
    );
    assert_eq!(f32::from_bits(words[0]), -15.5);
    assert_eq!(f32::from_bits(words[1]), -26.0);
    assert_eq!(unpack(words), Some(JASON));
    let m = unpack(packed(MANDY)).expect("Mandy's house");
    assert!((m[0] - MANDY[0]).abs() < 0.01 && (m[1] - MANDY[1]).abs() < 0.01);
    // Positive sectors too (low half x, high half y).
    assert_eq!(
        unpack([
            (-2.0f32).to_bits(),
            (-30.0f32).to_bits(),
            1.0f32.to_bits(),
            3 | (5 << 16)
        ]),
        Some([94.0, 130.0, 1.0])
    );
}

#[test]
fn a_sector_word_of_0_or_junk_is_no_position() {
    let mut words = packed(JASON);
    words[3] = 0;
    assert_eq!(unpack(words), None, "the world loads: no position");
    let mut words = packed(JASON);
    words[0] = f32::NAN.to_bits();
    assert_eq!(unpack(words), None);
    let mut words = packed(JASON);
    words[2] = 1e9f32.to_bits();
    assert_eq!(unpack(words), None);
}

#[test]
fn cells_are_25_m_by_25_m_by_8_m() {
    assert_eq!(cell_of(JASON), (-95, -222, 0));
    assert_eq!(
        cell_of([JASON[0], JASON[1], 9.0]),
        (-95, -222, 1),
        "upstairs"
    );
    assert_eq!(
        cell_of([JASON[0], JASON[1], -0.5]),
        (-95, -222, -1),
        "below"
    );
    assert_eq!(cell_of([0.0, 24.9, 7.9]), (0, 0, 0));
    assert_eq!(cell_of([-0.1, 25.0, 8.0]), (-1, 1, 1));
    // To the middle of a cell, horizontally.
    assert!(horizontal(cell_of(JASON), JASON) < 25.0 * 0.71);
    let apart = horizontal(cell_of(MANDY), JASON);
    assert!((150.0..175.0).contains(&apart), "{apart}");
}

#[test]
fn the_library_file_parses_appends_and_passes_junk_over() {
    let first = vec![
        ((-95, -222, 0), "aa".to_owned()),
        ((-89, -219, 0), "aa".to_owned()),
        ((-95, -222, 1), "bb".to_owned()),
    ];
    let text = library_lines(&first);
    assert_eq!(text, "-95 -222 0 aa\n-89 -219 0 aa\n-95 -222 1 bb\n");
    let lib = Library::parse(&text);
    assert_eq!((lib.cells.len(), lib.keys), (3, 3));
    assert_eq!(lib.key_cells["aa"], vec![(-95, -222, 0), (-89, -219, 0)]);
    // Appended runs: a pair seen again, a cut-short line and junk count once / not at all.
    let more = format!("{text}-95 -222 0 aa\n-95 -222\nx y z cc\n-90 -220 0 cc\n");
    let lib = Library::parse(&more);
    assert_eq!(lib.keys, 4);
    assert!(lib.fresh.is_empty(), "read pairs are on disk already");
    let mut lib = lib;
    assert!(!lib.add((-95, -222, 0), "aa"));
    assert!(lib.add((-95, -222, 0), "cc"));
}

#[test]
fn rings_near_and_far_on_foot_and_in_a_vehicle() {
    let has = |cells: &[(f32, bool, Cell)], c: Cell| cells.iter().find(|x| x.2 == c).map(|x| x.1);
    let here = cell_of(JASON);
    let foot = ring_cells(JASON, false);
    assert_eq!(has(&foot, here), Some(true));
    assert_eq!(
        has(&foot, (here.0, here.1, 2)),
        Some(true),
        "two floors up, near"
    );
    assert_eq!(has(&foot, (here.0, here.1, 3)), None);
    let east = |n: i32, z: i32| (here.0 + n, here.1, z);
    assert_eq!(has(&foot, east(2, 0)), Some(true), "~40 m: near ring");
    assert_eq!(has(&foot, east(4, 0)), Some(false), "~90 m: far ring");
    assert_eq!(has(&foot, east(4, 1)), Some(false));
    assert_eq!(has(&foot, east(4, 2)), None, "far ring: one floor");
    assert_eq!(has(&foot, east(6, 0)), None, "150 m: out on foot");
    let car = ring_cells(JASON, true);
    assert_eq!(
        has(&car, east(4, 0)),
        Some(true),
        "~90 m: near in a vehicle"
    );
    assert_eq!(
        has(&car, east(6, 0)),
        Some(false),
        "150 m: far in a vehicle"
    );
    assert_eq!(has(&car, east(8, 0)), None);
    assert!(foot.windows(2).all(|w| w[0].0 <= w[1].0), "nearest first");
    assert_eq!(foot[0].2, here);
}

#[test]
fn rings_are_scanned_on_a_new_cell_or_every_5_s() {
    let a = ((1, 2, 0), false);
    assert!(rescan_due(None, a, Duration::ZERO));
    assert!(!rescan_due(Some(a), a, Duration::from_secs(4)));
    assert!(rescan_due(Some(a), a, Duration::from_secs(5)));
    assert!(rescan_due(Some(a), ((1, 3, 0), false), Duration::ZERO));
    assert!(
        rescan_due(Some(a), ((1, 2, 0), true), Duration::ZERO),
        "got into a vehicle"
    );
}

// This tree's own.

/// Off unless asked for with `1`: with the switch unset the layer is build 49's.
#[test]
fn the_chunks_are_off_unless_asked_for() {
    assert!(!wanted_from(None));
    assert!(!wanted_from(Some("")));
    assert!(!wanted_from(Some("0")));
    assert!(!wanted_from(Some("on")));
    assert!(wanted_from(Some("1")));
    assert!(wanted_from(Some(" 1 ")));
    assert!(!on(), "nothing installed in a test");
}

/// A first ask is written down unless it was made already by other means (the drawn
/// list's keeping): those need no making ahead.
#[test]
fn a_first_ask_is_written_down_unless_made_by_other_means() {
    assert_eq!(kind_of(true, true), "ready");
    assert_eq!(kind_of(true, false), "late");
    assert_eq!(kind_of(false, false), "not_ahead");
    assert_eq!(kind_of(false, true), "made_otherwise");
    assert!(written_down("ready") && written_down("late") && written_down("not_ahead"));
    assert!(!written_down("made_otherwise"));
}

/// The plan around the player: the library's keys of the near ring first, the nearest
/// cell first, then the far ring's; each key once; nothing from out of range.
#[test]
fn the_plan_is_the_near_ring_then_the_far_ring_each_key_once() {
    let here = cell_of(JASON);
    let mut lib = Library::default();
    lib.add((here.0 + 4, here.1, 0), "far");
    lib.add((here.0 + 2, here.1, 0), "near2");
    lib.add(here, "here");
    lib.add((here.0 + 4, here.1, 0), "here");
    lib.add((here.0, here.1, 1), "upstairs");
    lib.add(cell_of(MANDY), "mandy");
    let foot = plan(&lib, JASON, false);
    let keys: Vec<(bool, &str)> = foot.iter().map(|(near, k)| (*near, k.as_str())).collect();
    assert_eq!(keys, [(true, "here"), (true, "upstairs"), (true, "near2"), (false, "far")]);
    // In a vehicle the rings are wider: the 90 m cell is near, Mandy's house (163 m) far.
    let car = plan(&lib, JASON, true);
    assert!(car.contains(&(true, "far".to_owned())));
    assert!(car.contains(&(false, "mandy".to_owned())));
    assert_eq!(car.len(), 5);
    // Without the library's pairs there is nothing to make ahead.
    assert!(plan(&Library::default(), JASON, false).is_empty());
}

/// A pipeline used again after a while idle is written down where the player stands
/// then, if the library has it (a first ask once found it not made), and once a cell.
#[test]
fn a_use_again_is_learned_for_the_librarys_keys_only() {
    let mut lib = Library::parse("-95 -222 0 aa\n");
    let mandy = cell_of(MANDY);
    learn_again_in(&mut lib, mandy, vec!["aa".to_owned(), "kept".to_owned(), "aa".to_owned()]);
    assert_eq!(lib.key_cells["aa"], vec![(-95, -222, 0), mandy]);
    assert!(!lib.key_cells.contains_key("kept"), "one kept from the menu on needs no place");
    assert_eq!(library_lines(&lib.fresh), format!("{} {} {} aa\n", mandy.0, mandy.1, mandy.2));
}
