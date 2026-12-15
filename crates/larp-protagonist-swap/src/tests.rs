//! Tests of larp's copy of the mod (not the mod's own: it has none). What can be checked without
//! the game: the roster and the leads' lists (alpha 2.0), the menu key's names and the settings
//! file (alpha 2.1 moves, alpha 2.2 menu key).

use crate::settings::{self, Group};

#[test]
fn the_roster_is_the_312_story_characters_with_unique_ids_and_keys() {
    let all = crate::roster::ALL;
    assert_eq!(all.len(), 312);
    let mut ids: Vec<&str> = all.iter().map(|c| c.0).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), all.len(), "ids are unique");
    let mut keys: Vec<u64> = all.iter().map(|c| c.2).collect();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), all.len(), "keys are unique");
    assert!(all.iter().all(|c| c.2 != 0 && matches!(c.3, b'f' | b'm' | b'?')));
    assert!(all.iter().all(|c| !settings::LEAD_KEYS.contains(&c.2)), "the leads are not in the roster");
}

#[test]
fn each_lead_has_themselves_the_main_cast_and_the_other_lead_first() {
    let lucia = settings::roster(0);
    let jason = settings::roster(1);
    assert_eq!((lucia[0].id, lucia[0].key), ("lucia", 0));
    assert_eq!((jason[0].id, jason[0].key), ("jason", 0));
    let ids = |list: &[settings::Character], n: usize| list[..n].iter().map(|c| c.id).collect::<Vec<_>>();
    assert_eq!(ids(lucia, settings::quick(0)), ["lucia", "vicki", "mandy", "baelux", "roxy", "jason"]);
    assert_eq!(ids(jason, settings::quick(1)), ["jason", "cal", "boobie", "drequan", "raul", "brian", "lucia"]);
    // In Lucia's list "jason" is Jason the character (his model), and the other way round.
    assert_eq!(lucia[5].key, settings::LEAD_KEYS[1]);
    assert_eq!(jason[6].key, settings::LEAD_KEYS[0]);
    // Everyone of the roster is offered to both, once.
    assert_eq!(lucia.len(), 1 + 312 + 1);
    assert_eq!(jason.len(), 1 + 312 + 1);
    assert_eq!(settings::group(0, 0), Group::Own);
    assert_eq!(settings::group(0, 1), Group::Main);
    assert_eq!(settings::group(0, 5), Group::Main);
    // After the main cast: the lead's own kind, then unknown, then the other kind (experimental).
    let groups: Vec<Group> = (6..lucia.len()).map(|i| settings::group(0, i)).collect();
    let first = |g: Group| groups.iter().position(|x| *x == g);
    assert!(first(Group::Same) < first(Group::Unknown) && first(Group::Unknown) < first(Group::Other));
    assert!(groups.windows(2).all(|w| !(w[0] == Group::Other && w[1] != Group::Other)), "the other kind comes last");
    let raul_for_lucia = lucia.iter().position(|c| c.id == "raul").unwrap();
    assert!(settings::other_kind(0, raul_for_lucia), "a man is experimental for Lucia");
    let vicki_for_jason = jason.iter().position(|c| c.id == "vicki").unwrap();
    assert!(settings::other_kind(1, vicki_for_jason), "a woman is experimental for Jason");
    assert!(!settings::other_kind(0, 1) && !settings::other_kind(0, 0));
}

#[test]
fn menu_keys_have_names_and_the_menus_own_keys_are_refused() {
    assert_eq!(settings::key_name(0x74), "F5");
    assert_eq!(settings::key_name(0x77), "F8");
    assert_eq!(settings::key_name(0x7B), "F12");
    assert_eq!(settings::key_name(0x2D), "Insert");
    assert_eq!(settings::key_name(0x4D), "M");
    assert_eq!(settings::key_name(0x37), "7");
    assert_eq!(settings::key_name(0x65), "Numpad5");
    assert_eq!(settings::key_name(0xBA), "0xba");
    for refused in [0x0D, 0x1B, 0x25, 0x26, 0x27, 0x28, 0x10, 0x11, 0x12, 0xA0, 0xA5, 0x5B, 0x5C, 0x01, 0x02, 0x04, 0xFF] {
        assert!(!settings::key_allowed(refused), "{refused:#x} may not open the menu");
    }
    for allowed in [0x74, 0x75, 0x2D, 0x41, 0x30, 0x60, 0xC0, 0x08] {
        assert!(settings::key_allowed(allowed), "{allowed:#x} may open the menu");
    }
}

/// The one test that touches the mod's global state (its folder and settings).
#[test]
fn the_settings_file_is_made_and_read_with_the_new_lines() {
    let dir = std::env::temp_dir().join(format!("larp-pswap-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    crate::SELF_PATH.set(dir.join("protagonist-swap")).unwrap();
    let ini = dir.join("protagonist-swap.ini");

    // No file: one is written with every line, as the defaults.
    let _ = settings::reload();
    let made = std::fs::read_to_string(&ini).unwrap();
    for line in ["mod = on", "lucia = lucia", "jason = jason", "lucia_body = own", "lucia_moves = own", "jason_moves = own", "menu_key = F5"] {
        assert!(made.contains(&format!("{line}\r\n")), "made file holds {line:?}:\n{made}");
    }
    assert_eq!(settings::menu_key(), 0x74);
    // A file this version writes says whether Jason played as someone else: no, at first.
    assert!(made.contains("jason_was_swapped = no\r\n") && !settings::swapped(1), "{made}");

    let read = |text: &str| {
        std::fs::write(&ini, text).unwrap();
        let _ = settings::reload();
    };
    // A file of before alpha 2.2 (no jason_was_swapped line), Jason as himself: taken as yes and
    // written, so that a save's bodiless outfit of his gets his own default look.
    read("mod = on\r\njason = jason\r\n");
    assert!(settings::swapped(1) && settings::character(1).key == 0);
    assert!(std::fs::read_to_string(&ini).unwrap().contains("jason_was_swapped = yes\r\n"));
    read("menu_key = F8\r\nlucia = mia\r\njason = vicki\r\njason_moves = other\r\nlucia_moves = theirs\r\n");
    assert_eq!(settings::menu_key(), 0x77);
    assert_eq!(settings::menu_key_name(), "F8");
    assert_eq!(settings::character(0).id, "mia");
    assert_eq!(settings::character(1).id, "vicki");
    assert_eq!((settings::moves(0), settings::moves(1)), (2, 1));
    read("menu_key = 0x2d\r\n");
    assert_eq!(settings::menu_key(), 0x2D);
    read("menu_key = numpad5 ; a comment\r\n");
    assert_eq!(settings::menu_key(), 0x65);
    // A key the menu itself uses, or nonsense: F5 again.
    for bad in ["menu_key = 0x0d", "menu_key = Escape", "menu_key = nonsense", "menu_key ="] {
        read("menu_key = F9\r\n");
        assert_eq!(settings::menu_key(), 0x78);
        read(&format!("{bad}\r\n"));
        assert_eq!(settings::menu_key(), 0x74, "{bad:?} gives F5");
    }
    // The menu's "Menu key" row writes the file, and refuses the menu's own keys.
    settings::set_menu_key(0x2E);
    assert!(std::fs::read_to_string(&ini).unwrap().contains("menu_key = Delete\r\n"));
    settings::set_menu_key(0x0D);
    assert_eq!(settings::menu_key(), 0x2E);
    // Picking a character remembers it for the picker.
    let mattia = settings::roster(1).iter().position(|c| c.id == "mattia").unwrap();
    settings::set_character(1, mattia);
    let text = std::fs::read_to_string(&ini).unwrap();
    assert!(text.contains("jason = mattia\r\n") && text.contains("jason_recent = mattia") && text.contains("jason_was_swapped = yes\r\n"), "{text}");
    assert_eq!(settings::recent(1).first(), Some(&mattia));
    // Jason back to himself from Mattia: swapped, and the frame tick dresses him (no ask).
    settings::set_character(1, 0);
    assert!(settings::swapped(1) && !settings::take_back(1));
    // Picked as himself while he already was (a bodiless save of alpha 1.3): his own look at once,
    // asked once.
    settings::set_character(1, 0);
    assert!(settings::take_back(1) && !settings::take_back(1));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The table the Menyoo plugin calls (`api`): what it lists is each lead's list as the F5 menu had
/// it, by the same groups, and nothing is chosen while the engine is not running.
#[test]
fn the_plugins_table_lists_each_leads_roster_and_refuses_while_the_engine_is_off() {
    use crate::api::{self, TABLE};
    use std::ffi::CStr;
    let text = |p: *const std::ffi::c_char| if p.is_null() { None } else { Some(unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_owned()) };
    assert_eq!(TABLE.magic, api::MAGIC);
    assert_eq!(TABLE.version, api::VERSION);
    assert_eq!(TABLE.size as usize, std::mem::size_of::<api::SwapTable>());
    assert_eq!(api::env_value(), format!("{:#x}", &TABLE as *const _ as usize));
    for lead in 0..2u32 {
        let list = settings::roster(lead as usize);
        assert_eq!((TABLE.count)(lead) as usize, list.len());
        for (i, c) in list.iter().enumerate() {
            assert_eq!(text((TABLE.id)(lead, i as u32)).as_deref(), Some(c.id));
            assert_eq!(text((TABLE.name)(lead, i as u32)).as_deref(), Some(c.name));
            assert_eq!((TABLE.group)(lead, i as u32), api::group_number(settings::group(lead as usize, i)));
            assert_eq!((TABLE.other_kind)(lead, i as u32) != 0, settings::other_kind(lead as usize, i));
        }
        assert!((TABLE.id)(lead, list.len() as u32).is_null());
        assert_eq!((TABLE.group)(lead, list.len() as u32), u32::MAX);
        assert_eq!(text((TABLE.group_name)(lead, api::GROUP_MAIN)).as_deref(), Some("Main cast"));
        assert_eq!(text((TABLE.group_name)(lead, api::GROUP_UNKNOWN)).as_deref(), Some("Others"));
    }
    assert_eq!(text((TABLE.group_name)(0, api::GROUP_SAME)).as_deref(), Some("Women"));
    assert_eq!(text((TABLE.group_name)(1, api::GROUP_OTHER)).as_deref(), Some("Women, experimental on Jason"));
    assert!((TABLE.group_name)(0, 5).is_null() && (TABLE.group_name)(2, 0).is_null());
    assert_eq!((TABLE.count)(2), 0);
    // No hooks placed in a test: nothing is chosen, and a bad place is refused first.
    assert_eq!((TABLE.running)(), 0);
    assert_eq!((TABLE.choose)(0, 1), api::NOT_RUNNING);
    assert_eq!((TABLE.choose)(2, 1), api::BAD_ARG);
    assert_eq!((TABLE.choose)(0, 100_000), api::BAD_ARG);
    // Every story character is in both lists once, the other lead besides.
    for lead in 0..2 {
        let ids: Vec<&str> = settings::roster(lead).iter().map(|c| c.id).collect();
        assert!(crate::story_characters().iter().all(|c| ids.iter().filter(|x| **x == c.0).count() == 1));
    }
}
