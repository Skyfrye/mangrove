//! The lists against the title's executable on disk: `LARP_UW_TEST_IMAGE` = the retail
//! executable's path, then `cargo test -p larp-ultrawide -- --ignored --nocapture`.
use crate::patches;

/// The executable's sections laid out at their RVAs, as a loader maps them.
fn mapped(path: &std::ffi::OsStr) -> Vec<u8> {
    let file = std::fs::read(path).expect("the title's executable");
    let u16_at = |at: usize| u16::from_le_bytes(file[at..at + 2].try_into().unwrap()) as usize;
    let u32_at = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
    let pe = u32_at(0x3c);
    let mut image = vec![0u8; u32_at(pe + 24 + 56)];
    let headers = u32_at(pe + 24 + 60);
    image[..headers].copy_from_slice(&file[..headers]);
    let table = pe + 24 + u16_at(pe + 20);
    for s in (0..u16_at(pe + 6)).map(|i| table + i * 40) {
        let (rva, raw, at) = (u32_at(s + 12), u32_at(s + 16), u32_at(s + 20));
        let n = raw.min(image.len() - rva).min(file.len().saturating_sub(at));
        image[rva..rva + n].copy_from_slice(&file[at..at + n]);
        let name = String::from_utf8_lossy(&file[s..s + 8]).trim_end_matches('\0').to_owned();
        println!("section {name:8} rva {rva:#x} virtual {:#x} raw {raw:#x}", u32_at(s + 8));
    }
    image
}

#[test]
#[ignore = "needs the title's executable (LARP_UW_TEST_IMAGE)"]
fn every_size_patches_the_title() {
    let image = mapped(&std::env::var_os("LARP_UW_TEST_IMAGE").expect("LARP_UW_TEST_IMAGE"));
    let read = |rva: usize, n: usize| image.get(rva..rva.checked_add(n)?).map(<[u8]>::to_vec);
    assert_eq!(patches::image_id(&read), Some(patches::BUILD), "the build");
    let table: Vec<f32> = read(0x654FC80, 32).unwrap().chunks(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
    println!("camera aspect table: {table:?}");
    for i in 0..5 {
        let e = read(0x615C0C0 + 16 * i, 16).unwrap();
        let d = |k: usize| u32::from_le_bytes(e[k..k + 4].try_into().unwrap());
        println!("preset {i}: {}x{} {} {}", d(0), d(4), d(8), d(12));
    }
    let sizes = [
        (2560, 1080), (3440, 1440), (3840, 1600), (5120, 1440), (5120, 2160), (3840, 1080), (2580, 1080), (3414, 1440),
        (3456, 1440), (2304, 1440), (2560, 1600), (1920, 1200), (3840, 2400), (3840, 2160),
    ];
    let mut failed = Vec::new();
    for size in sizes {
        match patches::patch_list(size, patches::BUILD.1 as usize + 0x1_0000, 0x1000, &read) {
            Ok(list) => println!("{size:?}: {} edits, HUD page {} bytes", list.image.len(), list.hud_page.len()),
            Err(bad) => failed.push((size, bad)),
        }
    }
    assert!(failed.is_empty(), "the title's code differs: {failed:x?}");
    // Every site, once, for the note.
    let list = patches::patch_list((3440, 1440), patches::BUILD.1 as usize + 0x1_0000, 0x1000, &read).unwrap();
    let mut sites: Vec<(usize, usize)> = list.image.iter().map(|p| (p.0, p.1.len())).collect();
    sites.sort();
    println!("sites {}", sites.iter().map(|(a, n)| format!("{a:x}+{n}")).collect::<Vec<_>>().join(" "));
}
