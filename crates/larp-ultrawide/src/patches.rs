//! The patch lists for the Xbox Series 1.0.2.1 title (PE time stamp `0x6AF783D4`): each group returns
//! `(rva, expected bytes, new bytes)` edits, and nothing here writes memory.
//!
//! Ported from VI-Ultrawide by outcome (<https://github.com/outcome/VI-Ultrawide>, v0.1.9, commit
//! `2368fc4`, MIT: `licenses/VI-ULTRAWIDE-MIT.txt`): its `patches.rs`. Taken: the resolution and aspect
//! group, the full-screen canvas fit, the loading art, the pause submenus, the HUD scale and the pause
//! map. Left out: every capacity patch (the render-target heaps, the page pool, the back-buffer block:
//! `apps/larp` hooks own those here), the safe zone, the field-of-view multiplier, the native-render
//! switch, the lighting past 4096 render pixels, the options file and the memory scan (this layer maps
//! the image itself and patches it before the title runs).

/// One edit: the RVA, the bytes expected there, the bytes that take their place (same length).
pub type Patch = (usize, Vec<u8>, Vec<u8>);
/// Reads `n` bytes of the mapped image at an RVA; `None` where it cannot.
pub type Read<'a> = &'a dyn Fn(usize, usize) -> Option<Vec<u8>>;

const PRESET_TABLE: usize = 0x615C0C0; // 5 entries of (w, h, fps, 1)
const ASSERT: usize = 0x247AF2B;
const HOOK: usize = 0x4FA3227;
const CAVE: usize = 0x5F40966;
const BACK_COPY: usize = 0x4FA3249;
const BACK_CMP: usize = 0x4FA322C;
const ASPECT_TABLE: usize = 0x654FC80;
const FALLBACK: usize = 0x615A3EC;
const SCREEN_RECT: usize = 0x58048D8;
const SCREEN_RECT_END: usize = 0x58048DC;
const BASE_ASPECT_GETTER: usize = 0x73C0D0;
const CAMERA_ASPECT_CALLS: [usize; 5] = [0x417AB11, 0x4193A69, 0x418AAC9, 0x41798AA, 0x4163225];
const STUB: usize = 0x5F409EE;
const FOV_ASPECT_DISP: usize = 0x4163244;
const OUTPUT_AT: usize = 0x224352B;
/// The end of the image's last `.text` page: every cave above lies below it.
const TEXT_TAIL_END: usize = 0x5F41000;

fn f32b(v: f64) -> [u8; 4] {
    (v as f32).to_le_bytes()
}
fn rel(target: usize, next: usize) -> [u8; 4] {
    (target as i64 - next as i64).to_le_bytes()[..4].try_into().unwrap()
}
pub(crate) fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn ui_cave(w: f64, h: f64) -> Vec<u8> {
    let (a, a2, b, b2) = (f32b(2.0 / 3840.0), f32b(2.0 / w), f32b(-2.0 / 2160.0), f32b(-2.0 / h));
    let mut c = Vec::new();
    // With the UI plane on (the flag at SERIES_S_UI) the UI and the pause map are drawn into their own plane with
    // (2/3840, -2/2160) already mapped to the full plane: the swap to (2/w, -2/h) is skipped then.
    c.extend(hex("803d"));
    c.extend(rel(SERIES_S_UI, CAVE + c.len() + 5));
    c.push(0x00);
    let j_skip = c.len();
    c.extend(hex("7500")); // jne done
    c.extend(hex("488d9424c000000031c9"));
    let lp = c.len();
    c.extend(hex("8b048a3d"));
    c.extend(a);
    c.extend(hex("7509c7048a"));
    c.extend(a2);
    c.extend(hex("eb183d"));
    c.extend(b);
    c.extend(hex("7511817c8aec")); // jne next; cmp dword [rdx+rcx*4-0x14], a2
    c.extend(a2);
    c.extend(hex("7507c7048a"));
    c.extend(b2);
    c.extend(hex("ffc183f978"));
    c.extend([0x72, (lp as i64 - (c.len() as i64 + 2)) as u8]);
    let done = c.len();
    c[j_skip + 1] = (done - (j_skip + 2)) as u8;
    c.extend(hex("4584ff0f85"));
    c.extend(rel(BACK_COPY, CAVE + c.len() + 4));
    c.push(0xe9);
    c.extend(rel(BACK_CMP, CAVE + c.len() + 4));
    assert!(CAVE + c.len() <= STUB);
    c
}

/// Pause submenus at console (4K) proportions: hooks Scaleform MovieImpl::SetViewport (rcx movie, rdx viewport,
/// rsi the game's movie wrapper when called from SETVP_CALLER). Every pause screen is the same generic movie built
/// by one init (returning to GENERIC_INIT_RET), and which screen it shows is only known later. So: the pause
/// sidebar is the first one built and stays alive under its submenus. A generic movie built while the remembered
/// root is alive and is the sidebar (wrapper +0x70/+0x74 = SIDEBAR_ID by then) is a submenu: it is marked and
/// each full-screen viewport for it gets a canvas of (w*s, h*s) drawn back at Viewport.Scale s. Any other generic
/// movie becomes the root. `state`: the address of four pointer-sized words (root wrapper, root movie, marked
/// wrapper, marked movie).
const SETVP: usize = 0x13CBCA0;
const SETVP_CALLER: usize = 0x13CBB37;
const GENERIC_INIT_RET: usize = 0x40421B0; // at [rsp+0xb0] on SetViewport entry
const MENU_CAVE: usize = 0x5F40B00;
const SIDEBAR_ID: (u32, u32) = (0x10, 0x7b);

fn menu_cave(w: u32, h: u32, s: f64, state: usize) -> Vec<u8> {
    let (cw, ch) = ((w as f64 * s).round() as u32, (h as f64 * s).round() as u32);
    let mut c = Vec::new();
    let mut fix: Vec<(usize, &str)> = vec![]; // rel32 slots to patch once the labels are known
    let mut jcc = |c: &mut Vec<u8>, op: &str, to: &'static str| {
        c.extend(hex(op));
        c.extend([0; 4]);
        fix.push((c.len() - 4, to));
    };
    c.extend(hex("4c8d15"));
    c.extend(rel(SETVP_CALLER, MENU_CAVE + 7)); // lea r10, [caller]
    c.extend(hex("4c391424"));
    jcc(&mut c, "0f85", "done"); // cmp [rsp], r10
    c.extend(hex("49ba"));
    c.extend((state as u64).to_le_bytes()); // mov r10, state
    c.extend(hex("4c8d1d"));
    c.extend(rel(GENERIC_INIT_RET, MENU_CAVE + c.len() + 4)); // lea r11, [init ret]
    c.extend(hex("4c399c24b0000000"));
    jcc(&mut c, "0f85", "check"); // cmp [rsp+0xb0], r11
    c.extend(hex("4d8b1a")); // mov r11, [r10]: root wrapper
    c.extend(hex("4d85db"));
    jcc(&mut c, "0f84", "root"); // test r11, r11
    c.extend(hex("41817b70"));
    c.extend(SIDEBAR_ID.0.to_le_bytes());
    jcc(&mut c, "0f85", "root");
    c.extend(hex("41817b74"));
    c.extend(SIDEBAR_ID.1.to_le_bytes());
    jcc(&mut c, "0f85", "root");
    c.extend(hex("4d8b9bc0000000")); // mov r11, [r11+0xc0]: its movie
    c.extend(hex("4d3b5a08"));
    jcc(&mut c, "0f85", "root"); // cmp r11, [r10+8]
    c.extend(hex("49897210"));
    c.extend(hex("49894a18"));
    jcc(&mut c, "e9", "size"); // mark (rsi, rcx)
    let l_root = c.len();
    c.extend(hex("498932"));
    c.extend(hex("49894a08")); // root = (rsi, rcx)
    c.extend(hex("49c7421000000000"));
    jcc(&mut c, "e9", "done"); // mov qword [r10+0x10], 0
    let l_check = c.len();
    c.extend(hex("49397210"));
    jcc(&mut c, "0f85", "done"); // cmp [r10+0x10], rsi
    c.extend(hex("49394a18"));
    jcc(&mut c, "0f85", "done"); // cmp [r10+0x18], rcx
    let l_size = c.len();
    c.extend(hex("817a10"));
    c.extend(w.to_le_bytes());
    jcc(&mut c, "0f85", "done");
    c.extend(hex("817a14"));
    c.extend(h.to_le_bytes());
    jcc(&mut c, "0f85", "done");
    for (off, v) in [(0x08u8, 0u32), (0x0c, 0), (0x10, cw), (0x14, ch), (0x2c, (s as f32).to_bits()), (0x00, cw), (0x04, ch)] {
        if off == 0 {
            c.extend(hex("c702"));
        } else {
            c.extend([0xc7, 0x42, off]);
        }
        c.extend(v.to_le_bytes());
    }
    let l_done = c.len();
    for (at, to) in fix {
        let t = match to {
            "done" => l_done,
            "check" => l_check,
            "root" => l_root,
            _ => l_size,
        };
        c[at..at + 4].copy_from_slice(&rel(t, at + 4));
    }
    c.extend(hex("56574883ec68e9")); // the replaced entry: push rsi; push rdi; sub rsp, 0x68
    c.extend(rel(SETVP + 6, MENU_CAVE + c.len() + 4));
    assert!(MENU_CAVE + c.len() <= TEXT_TAIL_END, "past the end of the .text page tail");
    c
}

/// The output size handed to the screen size setter at `OUTPUT_AT`: the size asked for is written into the
/// title's device settings (+0x204/+0x208) and set, whatever mode its own list would have matched.
fn output_code(rx: u32, ry: u32) -> Vec<u8> {
    const LEN: usize = 61;
    let mut c = vec![0xb8];
    c.extend(rx.to_le_bytes());
    c.extend(hex("898604020000bf"));
    c.extend(ry.to_le_bytes());
    c.extend(hex("89be080200008b2d"));
    c.extend(rel(0xA9438D0, OUTPUT_AT + c.len() + 4));
    c.extend(hex("89c189fae8"));
    c.extend(rel(0x2478130, OUTPUT_AT + c.len() + 4));
    c.extend([0x39, 0xfd, 0x74, (LEN - (c.len() + 4)) as u8, 0xb1, 0x01, 0xe8]);
    c.extend(rel(0xd8c3a0, OUTPUT_AT + c.len() + 4));
    c.extend([0xeb, (LEN - (c.len() + 2)) as u8]);
    assert!(c.len() <= LEN);
    c.resize(LEN, 0xcc);
    c
}

fn output(rx: u32, ry: u32) -> Patch {
    let old = hex("8b0d9b0370088b860402000039c1750d8b9608020000e8ea4b2300eb208bbe080200008b2d7c03700889c189fae8d34b230039fd7407b101e8388eb4fe");
    let c = output_code(rx, ry);
    assert_eq!(c.len(), old.len());
    (OUTPUT_AT, old, c)
}

/// Which of the title's eight camera aspect values a picture of `aspect` takes: the index, and whether
/// entry 5 (1.25, the only one replaced) has to become `aspect` first because none is within 0.005.
pub(crate) fn aspect_entry(table: &[f32], aspect: f32) -> (usize, bool) {
    let mut t = table.to_vec();
    let replace = !t.iter().any(|v| (v - aspect).abs() < 0.005);
    if replace {
        t[5] = aspect;
    }
    let i = (0..t.len()).min_by(|&a, &b| (t[a] - aspect).abs().total_cmp(&(t[b] - aspect).abs())).unwrap();
    (i, replace)
}

/// Resolution and aspect: the preset table, the pool assert, the output size, the UI composite projection, the
/// default viewport, the in-game screen rectangle, the camera aspect (3D and cutscenes) and the FOV aspect
/// factor. `(uw, uh)` is the UI size ([`ui_size`]).
fn resolution((rx, ry): (u32, u32), (uw, uh): (u32, u32), read: Read) -> Option<Vec<Patch>> {
    let (w, h) = (rx as f64, ry as f64);
    let mut p: Vec<Patch> = Vec::new();
    for i in 0..5usize {
        let at = PRESET_TABLE + 16 * i;
        let cur = read(at, 16)?;
        let d = |k: usize| u32::from_le_bytes(cur[k..k + 4].try_into().unwrap());
        if i == 4 || d(0) as u64 * d(4) as u64 >= rx as u64 * ry as u64 {
            let mut new = cur.clone();
            new[..4].copy_from_slice(&rx.to_le_bytes());
            new[4..8].copy_from_slice(&ry.to_le_bytes());
            p.push((at, cur, new));
        }
    }
    p.push((ASSERT, hex("7601"), hex("eb01")));
    p.push(output(rx, ry));
    // The Series S profile upscales with FSR4 (type 7), which only ships 1920x1080 tables: any other output divides
    // by zero at +0x28f03e8. Take the title's own upscaler (type 6, what Series X uses) instead.
    if (rx, ry) != (1920, 1080) {
        p.push((0x7e9426, hex("0f45c1"), hex("909090")));
    }
    // UI_SIZE is the output size, except with the flag at SERIES_S_UI, where +0x1de411f takes a fixed 3840x2160.
    // Always take the output size (Series X's branch).
    p.push((0x1de411f, hex("490f44c7490f44f6"), hex("4c89f8904c89f690")));
    let cave = ui_cave(w, h);
    p.push((CAVE, vec![0xcc; cave.len()], cave));
    let mut j = vec![0xe9];
    j.extend(rel(CAVE, HOOK + 5));
    p.push((HOOK, hex("4584ff751d"), j));
    p.push((FALLBACK, [3840f32.to_le_bytes(), 2160f32.to_le_bytes()].concat(), [(w as f32).to_le_bytes(), (h as f32).to_le_bytes()].concat()));
    p.push((SCREEN_RECT, rel(0xA9438EC, SCREEN_RECT_END).to_vec(), rel(0xA9438CC, SCREEN_RECT_END).to_vec()));
    // The pixel size the UI scales by (1/w, 1/h at 0xA9E8890) is also taken from the 4K size when a flag is set.
    p.push((0x1F77FC8, rel(0xA9438CC, 0x1F77FCC).to_vec(), rel(0xA9438EC, 0x1F77FCC).to_vec()));
    // Past 16:9 this writes a narrowed centered window (0x7659A3C/44) for the UI; always skip it (jbe -> jmp).
    p.push((0x32BE289, hex("762c"), hex("eb2c")));
    p.push((0x1F77FD7, rel(0xA9438D0, 0x1F77FDB).to_vec(), rel(0xA9438F0, 0x1F77FDB).to_vec()));
    // With the UI plane on: the plane's target, sized from the 4K slot. The UI draws into it 1:1 at the UI size
    // (output * K), so it gets that size.
    let mov = |op: &str, v: u32| [hex(op), v.to_le_bytes().to_vec(), vec![0x90]].concat();
    p.push((0x5EB2614, [hex("448b0d"), rel(0xA9438F0, 0x5EB261B).to_vec()].concat(), mov("41b9", uh)));
    p.push((0x5EB261B, [hex("448b05"), rel(0xA9438EC, 0x5EB2622).to_vec()].concat(), mov("41b8", uw)));
    let tbl: Vec<f32> = read(ASPECT_TABLE, 32)?.chunks(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
    let aspect = (w / h) as f32;
    let (i, replace) = aspect_entry(&tbl, aspect);
    if replace {
        p.push((ASPECT_TABLE + 0x14, 1.25f32.to_le_bytes().to_vec(), aspect.to_le_bytes().to_vec()));
    }
    let entry = ASPECT_TABLE + 4 * i;
    let mut stub = hex("c5fa1005");
    stub.extend(rel(entry, STUB + 8));
    stub.push(0xc3);
    p.push((STUB, vec![0xcc; 9], stub));
    for c in CAMERA_ASPECT_CALLS {
        p.push((c + 1, rel(BASE_ASPECT_GETTER, c + 5).to_vec(), rel(STUB, c + 5).to_vec()));
    }
    p.push((FOV_ASPECT_DISP, rel(0x615A1C0, FOV_ASPECT_DISP + 4).to_vec(), rel(entry, FOV_ASPECT_DISP + 4).to_vec()));
    Some(p)
}

/// "LOAD SAVED GAME?" and its like are full-screen 3840x2160 canvases set to stretch, so on a wider screen the text
/// was drawn stretched. Where the layout fetches such a canvas's design size (+0x12a5002, rbx its owner, rdi the
/// viewport size), first widen the design to the viewport's aspect: the stretch is then uniform and the band still
/// spans the screen. Any other fit mode, design size, or a screen no wider than 16:9 is left as it was.
const FIT_HOOK: usize = 0x12a5002;
const FIT_CAVE: usize = 0x5F40A00; // zero-filled .text tail, before MENU_CAVE
const DESIGN_GETTER: usize = 0x7bcd50;

fn fit_cave() -> Vec<u8> {
    let mut a = Asm::at(FIT_CAVE);
    a.b("488b83e8000000").b("4885c0").j("0f84", "out") // mov rax, [rbx+0xe8]; test rax, rax
        .b("83781c01").j("0f85", "out") // cmp dword [rax+0x1c], 1: stretch
        .b("80b95501000000").j("0f84", "out") // cmp byte [rcx+0x155], 0: has its own design size
        .b("48b8").d(3840f32.to_bits()).d(2160f32.to_bits()) // mov rax, (3840.0, 2160.0)
        .b("48398198000000").j("0f85", "out") // cmp [rcx+0x98], rax
        .b("837f0400").j("0f84", "out") // cmp dword [rdi+4], 0
        .b("c5fa10819c000000c5fa5907c5fa5e4704") // xmm0 = design.h * view.w / view.h
        .b("c5fa5f8198000000c5fa118198000000") // design.w = max(xmm0, design.w)
        .l("out").b("e9").to(DESIGN_GETTER);
    a.resolve();
    assert!(a.c.len() <= SHOWALL_CAVE - FIT_CAVE);
    a.c
}

/// Loading screen art: the loading screens' Scaleform movies (2560x1440 stage) are set to NoBorder (scale mode 3),
/// which zooms the stage until it covers the viewport, so on a wider screen the top and bottom of the art are cut off.
/// Where MovieImpl's view update reads the scale mode (+0x13cc16f `mov eax, [rsi+0xf0]`), NoBorder is taken as
/// ShowAll (1): the whole stage, centred. Their layers reach past the stage, so at the update's entry (+0x13cc090,
/// rcx the movie) such a movie also gets a scissor rect of the 16:9 stage.
const VIEW_UPDATE: usize = 0x13CC090;
const VIEW_ENTRY: &str = "565755534881ecc8000000";
const SCALE_MODE_READ: usize = 0x13CC16F;
const SHOWALL_CAVE: usize = FIT_CAVE + 0x6E; // right after FIT_CAVE's code (0x6e bytes), up to MENU_CAVE

fn showall_cave() -> (Vec<u8>, usize) {
    let mut a = Asm::at(SHOWALL_CAVE);
    a.b("83b9f000000003").j("0f85", "out") // cmp dword [rcx+0xf0], 3 (NoBorder); jne out
        .b("8b81bc000000").b("6bc010").b("99").b("41b809000000").b("41f7f8") // eax = height * 16 / 9: the stage's width
        .b("448b89b8000000").b("4439c8").j("0f8d", "out") // r9d = width; cmp eax, r9d; jge out (not wider than 16:9)
        .b("4129c1").b("41d1f9").b("440389b0000000") // r9d = left + (width - eax) / 2
        .b("448989c0000000").b("448b91b4000000").b("448991c4000000") // scissor left; scissor top = top
        .b("8981c8000000").b("448b91bc000000").b("448991cc000000") // scissor width = eax; scissor height = height
        .b("8389d000000004") // or dword [rcx+0xd0], 4: use the scissor rect
        .l("out").b(VIEW_ENTRY).b("e9").to(VIEW_UPDATE + VIEW_ENTRY.len() / 2);
    let mode_at = a.c.len();
    a.b("8b86f0000000") // mov eax, [rsi+0xf0]: the movie's scale mode
        .b("83f803").b("7505").b("b801000000") // cmp eax, 3 (NoBorder); jne +5; mov eax, 1 (ShowAll)
        .b("e9").to(SCALE_MODE_READ + 6);
    a.resolve();
    assert!(SHOWALL_CAVE + a.c.len() <= MENU_CAVE);
    (a.c, mode_at)
}

fn loading_art() -> Vec<Patch> {
    let (cave, mode_at) = showall_cave();
    let jmp = |from: usize, to: usize, len: usize| {
        let mut j = vec![0xe9];
        j.extend(rel(to, from + 5));
        j.resize(len, 0x90);
        j
    };
    vec![
        (SHOWALL_CAVE, vec![0; cave.len()], cave),
        (VIEW_UPDATE, hex(VIEW_ENTRY), jmp(VIEW_UPDATE, SHOWALL_CAVE, VIEW_ENTRY.len() / 2)),
        (SCALE_MODE_READ, hex("8b86f0000000"), jmp(SCALE_MODE_READ, SHOWALL_CAVE + mode_at, 6)),
    ]
}

// ---- HUD scale ----
// The HUD lays itself out in the UI size (UI_SIZE, int w/h), read through 3 getters and 58 direct loads. Every one
// of them returns that size times K (a 4K-proportioned UI), so every movie is laid out, rendered and placed for a K
// times larger screen and drawn back over the real one: 1/K the size. A 16:9 UI size instead (HUD in a centered
// 16:9 box) stretches: the UI target is sized from it but D-pad markers stay in screen pixels.
const UI_SIZE: usize = 0x92D7924;
const HUD_UPDATE: usize = 0x590C90; // per-wrapper update (rcx = wrapper): viewport re-apply, Advance, display
const HUD_HASHES: [u32; 2] = [0x944FA9D9, 0x3D88F3F5]; // joaat("hud"), joaat("minimap") at [[wrapper+0xb0]]
/// The bytes of the HUD page ([`Patches::hud_page`]): ours, near the image, readable, writable and executable.
pub const HUD_MEM: usize = 0x2000;
// Every instruction that loads UI_SIZE (+0 or +4) through a rip-relative operand, with its bytes.
const HUD_SITES: [(usize, &str); 66] = [(0x323910E, "4c8d350fe80906"), (0x323911C, "4c8d2505e80906"), (0x5B6D756, "488d15cba17603"), (0x5B6D7BF, "488d0d5ea17603"),(0x1204CA, "c5fa2a0552741b09"), (0x1204E1, "c5f22a0d3f741b09"), (0x20B464, "c5f96e05bcc40c09"), (0x20B46C, "c4e3792205aec40c0901"), (0x73C7C0, "c5fa2a055cb1b908"), (0x73C7C8, "c5f22a0d58b1b908"), (0x961776, "8b05ac619708"), (0x96177C, "448b0da1619708"), (0xCAB820, "8b05fec06208"), (0xCAB828, "8b05fac06208"), (0x156B7A7, "c5fa2a0575c1d607"), (0x156B7D7, "c5f22a0d49c1d607"), (0x17C0BFA, "3b05246db107"), (0x17C0C08, "3b051a6db107"), (0x1833FE3, "c5f22a0d3d39aa07"), (0x1833FED, "c5fa2a052f39aa07"), (0x1A4B883, "c5f96e0599c08807"), (0x1A4B88F, "c4e37922058fc0880701"), (0x1EDB02D, "8b0df5c83f07"), (0x1EDB046, "8b05d8c83f07"), (0x1EDC2B4, "448b0d6db63f07"), (0x1EDC2BB, "448b0562b63f07"), (0x1FB4E38, "8b35e62a3207"), (0x1FB4E3E, "8b2de42a3207"), (0x23402DD, "c5f96e053f76f906"), (0x23402F3, "c4e37922352b76f90601"), (0x25D3945, "8b05dd3fd006"), (0x25D394B, "448b0dd23fd006"), (0x25EFAD0, "8b054e7ece06"), (0x25EFAE0, "8b05427ece06"), (0x2627EEF, "8b052ffaca06"), (0x2627EF5, "8b0d2dfaca06"), (0x27F6BC7, "8b35570dae06"), (0x27F6BCD, "8b3d550dae06"), (0x28C0794, "c5f22a058871a106"), (0x28C07B1, "c5f22a0d6f71a106"), (0x28EDCBB, "c5f96e05619c9e06"), (0x28EDD00, "c4e37922051e9c9e0601"), (0x28FDE4A, "8b1dd89a9d06"), (0x28FDE50, "8b2dce9a9d06"), (0x32BCF46, "c5fa2a05d6a90106"), (0x32BCF56, "c5f22a0dcaa90106"), (0x32BE26D, "c5f22a05af960106"), (0x32BE275, "c5f22a0dab960106"), (0x3A00051, "c5f96e05cb788d05"), (0x3A00086, "c4e379220598788d0501"), (0x3C2DD60, "c5fa2a05bc9b6a05"), (0x3C2DD68, "c5f22a0db89b6a05"), (0x4F21F00, "8b05225a3b04"), (0x4F21F10, "8b050e5a3b04"), (0x5B67ADC, "448b0d45fe7603"), (0x5B67AE3, "448b053afe7603"), (0x5B67BBA, "448b0d67fd7603"), (0x5B67BC1, "448b055cfd7603"), (0x5B6D9CA, "c5fa2a35529f7603"), (0x5B6D9D2, "c5fa2a3d4e9f7603"), (0x5BC2A2C, "8b1df24e7103"), (0x5BC2A32, "8b2df04e7103"), (0x5BFA640, "8b05ded26d03"), (0x5BFA648, "448b05d9d26d03"), (0x5EFBD20, "8b05febb3d03"), (0x5EFBD28, "8b05fabb3d03")];

/// The menus and HUD are designed for 3840x2160: the factor that lays them out for a screen at least that big in both
/// directions. Below 16:9 the width decides.
fn ui_scale(w: u32, h: u32) -> f64 {
    (2160.0 / h as f64).max(3840.0 / w as f64).max(1.0)
}

/// K = UI size multiplier (UI drawn 1/K the size) for a `rx` x `ry` output; `None` = leave the UI alone (a
/// 16:9 output of 4K's size or more).
pub fn hud_k((rx, ry): (u32, u32)) -> Option<f64> {
    // 4K proportions. The UI target can't be wider or taller than 16384 (the largest 2D texture), so very wide
    // screens get a slightly larger UI.
    let k = ui_scale(rx, ry).min(16384.0 / rx.max(ry) as f64);
    if (k - 1.0).abs() > 1e-3 {
        return Some(k);
    }
    // At exactly 4K proportions off 16:9 (e.g. 5120x2160) the unscaled UI drifts the pause map's cursor ring;
    // the scaled UI path keeps it centred, so lay it out 1% smaller.
    (rx as u64 * 9 != ry as u64 * 16).then_some(1.01)
}

/// The size the UI is laid out at for a `res` output: the output times [`hud_k`].
pub fn ui_size(res: (u32, u32)) -> (u32, u32) {
    hud_k(res).map_or(res, |k| ((res.0 as f64 * k).round() as u32, (res.1 as f64 * k).round() as u32))
}

/// Tiny assembler: bytes at RVA `at`, rel32 to RVAs or to labels resolved by `resolve`.
struct Asm {
    at: usize,
    c: Vec<u8>,
    labels: Vec<(&'static str, usize)>,
    fix: Vec<(usize, &'static str)>,
}
impl Asm {
    fn at(at: usize) -> Self {
        Asm { at, c: vec![], labels: vec![], fix: vec![] }
    }
    fn b(&mut self, h: &str) -> &mut Self {
        self.c.extend(hex(h));
        self
    }
    fn d(&mut self, v: u32) -> &mut Self {
        self.c.extend(v.to_le_bytes());
        self
    }
    fn to(&mut self, rva: usize) -> &mut Self {
        let n = self.at + self.c.len() + 4;
        self.c.extend(rel(rva, n));
        self
    }
    fn j(&mut self, op: &str, l: &'static str) -> &mut Self {
        self.b(op);
        self.fix.push((self.c.len(), l));
        self.c.extend([0; 4]);
        self
    }
    fn l(&mut self, l: &'static str) -> &mut Self {
        self.labels.push((l, self.c.len()));
        self
    }
    /// disp32 to `rva` for an instruction that has one imm8 after the displacement
    fn to_imm(&mut self, rva: usize) -> &mut Self {
        let n = self.at + self.c.len() + 5;
        self.c.extend(rel(rva, n));
        self
    }
    /// cmp byte [rip+rva], 0
    fn cmp0(&mut self, rva: usize) -> &mut Self {
        self.cmp_b(rva, 0)
    }
    /// cmp byte [rip+rva], imm8
    fn cmp_b(&mut self, rva: usize, imm: u8) -> &mut Self {
        self.b("803d");
        let n = self.at + self.c.len() + 5;
        self.c.extend(rel(rva, n));
        self.c.push(imm);
        self
    }
    fn rva(&self, l: &str) -> usize {
        self.at + self.labels.iter().find(|x| x.0 == l).unwrap().1
    }
    fn resolve(&mut self) {
        for (p, l) in std::mem::take(&mut self.fix) {
            let t = self.labels.iter().find(|x| x.0 == l).unwrap_or_else(|| panic!("label {l}")).1;
            self.c[p..p + 4].copy_from_slice(&rel(t, p + 4));
        }
    }
    /// r10d = [[reg+0xb0]] when that is a plausible pointer; jump to `yes` for the hud/minimap hashes, else `no`.
    fn hud_hash(&mut self, rcx: bool, yes: &'static str, no: &'static str) -> &mut Self {
        self.b(if rcx { "4c8b91b0000000" } else { "4c8b96b0000000" }) // mov r10, [rcx/rsi+0xb0]
            .b("4981fa00000100").j("0f82", no) // cmp r10, 0x10000; jb
            .b("49bbffffffffff7f0000").b("4d39da").j("0f87", no) // cmp r10, 0x7fffffffffff; ja
            .b("41f6c207").j("0f85", no) // test r10b, 7; jnz
            .b("458b12"); // mov r10d, [r10]
        for h in HUD_HASHES {
            self.b("4181fa").d(h).j("0f84", yes);
        }
        self.j("e9", no)
    }
}

/// The HUD page at RVA `at`: (its bytes, the jumps into it). Page layout: 8 thread ids (threads inside a
/// hud/minimap update), the scaled UI size (+0x20), the switch byte (+0x28, 0), then code. Switch 0: every read of
/// the UI size returns the scaled size; the game then sizes every movie's render target and viewport for it and
/// draws it back over the screen. 1: everything native. 2: like 0, but only threads inside a hud/minimap update.
fn hud_stubs(w: u32, h: u32, k: f64, at: usize) -> (Vec<u8>, Vec<Patch>) {
    let (tids, gs, off) = (at, at + 0x20, at + 0x28);
    let r = |v: f64| v.round() as u32;
    let mut a = Asm::at(at);
    a.c = vec![0; 0x20];
    a.d(r(w as f64 * k)).d(r(h as f64 * k)).c.resize(0x80, 0);
    // chk: ZF = the current thread is in a hud/minimap update. Keeps every register but the flags.
    a.l("chk").b("50").b("658b042548000000"); // push rax; mov eax, gs:[0x48] (thread id)
    for i in 0..8 {
        a.b("3b05").to(tids + 4 * i).j("0f84", "chk_y");
    }
    a.b("58c3").l("chk_y").b("58c3");
    // HUD_UPDATE entry: hud/minimap wrappers run the original with this thread's id in a free slot.
    let upd = "5657534883ec30";
    // Pause map overlays (see pause_map) were given the target map size before their movie existed: while the
    // movie viewport (movie +0xa8, ints) is still the scaled size, flag the viewport for re-apply (+0xcc |= 0x40).
    let (sw, sh) = (r(w as f64 * k), r(h as f64 * k));
    let pair = |x: u32, y: u32| (x as f32).to_bits() as u64 | ((y as f32).to_bits() as u64) << 32;
    a.l("upd").b("4c8b91a0000000").b("49bb").c.extend(pair(w, h).to_le_bytes());
    a.cmp0(SERIES_S_UI).j("0f84", "upd_chk")
        .cmp_b(SETTINGS_APPLY, 0x41).j("0f84", "upd_hash")
        .b("49bb").c.extend(pair(3840, 2160).to_le_bytes());
    a.l("upd_chk").b("4d39da").j("0f85", "upd_hash") // mov r10, [rcx+0xa0]; cmp r10, r11; jne
        .b("4c8b91c0000000").b("4d85d2").j("0f84", "upd_hash").b("49bb").c.extend((sw as u64 | (sh as u64) << 32).to_le_bytes());
    a.b("4d399aa8000000").j("0f85", "upd_hash").b("8089cc00000040"); // cmp [movie+0xa8], (sw, sh) ints; jne; or byte [rcx+0xcc], 0x40
    a.l("upd_hash").hud_hash(true, "upd_hud", "upd_orig")
        .l("upd_orig").b(upd).b("e9").to(HUD_UPDATE + upd.len() / 2)
        .l("upd_hud").b("534883ec20").b("65448b0c2548000000") // push rbx; sub rsp, 0x20; mov r9d, gs:[0x48]
        .b("488d1d").to(tids).b("4531db") // lea rbx, [tids]; xor r11d, r11d
        .l("upd_s1").b("31c0").b("f0460fb10c9b").j("0f84", "upd_s2") // xor eax, eax; lock cmpxchg [rbx+r11*4], r9d
        .b("41ffc3").b("4183fb08").j("0f82", "upd_s1").b("31db").j("e9", "upd_s3") // no free slot: rbx = 0
        .l("upd_s2").b("4a8d1c9b") // lea rbx, [rbx+r11*4]
        .l("upd_s3").j("e8", "upd_orig").b("4885db").j("0f84", "upd_s4").b("c70300000000") // free the slot
        .l("upd_s4").b("4883c4205bc3");
    let mut p: Vec<Patch> = vec![];
    // Each load: (flags kept) the scaled copy while the switch is 0 (or 2 on a hud/minimap update thread), else the real one.
    for (site, bytes) in HUD_SITES {
        let ins = hex(bytes);
        let n = ins.len();
        let d = if n == 10 { 5 } else { n - 4 }; // vpinsrd carries an imm8 after the displacement
        let target = (site + n).wrapping_add_signed(i32::from_le_bytes(ins[d..d + 4].try_into().unwrap()) as isize);
        assert!(target == UI_SIZE || target == UI_SIZE + 4, "{site:#x}");
        let stub = at + a.c.len();
        // per-site labels: the three forward jumps are patched by hand below
        a.b("9c"); // pushfq
        a.cmp0(off).b("0f84").d(0); // cmp byte [off], 0; je scaled
        let j0 = a.c.len();
        a.b("803d").to_imm(off).b("02").b("0f85").d(0); // cmp byte [off], 2; jne native
        let j1 = a.c.len();
        let chk = a.rva("chk");
        a.b("e8").to(chk).b("0f85").d(0); // call chk; jne native
        let j2 = a.c.len();
        for (i, src) in [gs + target - UI_SIZE, target].into_iter().enumerate() {
            let here = a.c.len();
            let set = |a: &mut Asm, j: usize| a.c[j - 4..j].copy_from_slice(&((here - j) as u32).to_le_bytes());
            if i == 0 {
                set(&mut a, j0);
            } else {
                set(&mut a, j1);
                set(&mut a, j2);
            }
            a.b("9d"); // popfq
            let s = a.c.len();
            a.c.extend(&ins);
            let next = at + a.c.len();
            a.c[s + d..s + d + 4].copy_from_slice(&rel(src, next));
            a.b("e9").to(site + n);
        }
        let mut j = vec![0xe9];
        j.extend(rel(stub, site + 5));
        j.resize(n, 0x90);
        p.push((site, ins, j));
    }
    pause_map(&mut a, &mut p, (w, h), (r(w as f64 * k), r(h as f64 * k)));
    p.extend(HUD_DEPTH.map(|(at, old)| (at, hex(old), vec![0x90; 6])));
    a.resolve();
    assert!(a.c.len() <= HUD_MEM);
    let mut j = vec![0xe9];
    j.extend(rel(a.rva("upd"), HUD_UPDATE + 5));
    j.resize(upd.len() / 2, 0x90);
    p.push((HUD_UPDATE, hex(upd), j));
    (a.c.clone(), p)
}

// ---- pause map under the scaled UI ----
// The map is a 3D view plus two overlay movies (blips, player, route), all sized from the UI size, while its cursor
// ring lives in a 16:9 stage centred in the UI. With the scaled UI the camera drew a UI-sized window into the screen.
// Fix: the camera window and the overlay movies get the native size when they were handed the scaled UI size, and the
// cursor keeps its UI position in 16:9-stage px (+0x140 of the cursor, which the ring's UI binding reads) while every
// game reader of it gets camera (native) px.
/// Set while the UI (pause map included) is drawn into its own plane: UI-sized, scaled to the screen.
const SERIES_S_UI: usize = 0xA9438F4;
/// `frame_settings_mgr_apply` (stock prologue `41 57`: push r15). A layer that detours it to keep `uiResolution` at
/// 3840x2160 (this one does: `larp_hle::settings` `ui_layout`) makes the pause map overlays project in 3840x2160
/// instead of the scaled UI size; the code below reads the first byte at run time to tell.
const SETTINGS_APPLY: usize = 0x1D70C40;
const MAP_CAM: (usize, &str) = (0xACA563, "c4e36921c310"); // vinsertps xmm0, xmm2, xmm3, 0x10: SetWindow (w, h)
const MAP_OVERLAYS: (usize, &str) = (0x2A60E7D, "c4e34121f610"); // vinsertps xmm6, xmm7, xmm6, 0x10: overlay size
const MAP_WINDOW: (usize, &str) = (0x1833EA0, "5657534883ec50"); // map window from the UI size (pause map) or constants
const CURSOR_X: (usize, &str) = (0x2324701, "c5fa100b488db740010000"); // vmovss xmm1, [rbx]; lea rsi, [rdi+0x140]
const CURSOR_Y: (usize, &str) = (0x2324714, "c5fa104b04"); // vmovss xmm1, [rbx+4]
const CURSOR_DRAW: (usize, &str) = (0x232474A, "c5fb1006488d542440c5f82902"); // px for the map renderer 0x2a7ebe0
/// Loads of the cursor's +0x140 (site, bytes, xmm, camera px; false = UI px for the normaliser that divides by it).
const CURSOR_READS: [(usize, &str, u8, bool); 5] = [
    (0x2324F1D, "c5fb108740010000", 0, true),  // pick 0x2a7eb60
    (0x2322FEC, "c5fb108640010000", 0, true),  // hover / blip hit 0x2324d50
    (0x23240FA, "c5fb108740010000", 0, true),  // getter 0x23240d0 (marker placement)
    (0x232415D, "c5fb10b140010000", 6, true),  // query 0x22da890
    (0x2324356, "c5fb108740010000", 0, false), // normaliser 0x2324330 (px / UI size)
];
// With the render size equal to the output size the game gives the HUD the render-sized 3D depth buffer, which cut
// prompts and the rest of the scaled HUD off outside it. NOP the two `jne`s that choose it, so the game always
// allocates its own HUD depth (at the UI size) and hands that out.
const HUD_DEPTH: [(usize, &str); 2] = [
    (0x31A7DC, "0f858e08b504"),  // getter: native size -> scene depth
    (0x1EDBA18, "0f85d7130000"), // allocation: native size -> no HUD depth
];

/// The renderer converts camera px to and from window units with the map window (renderer +0x19a44), which stays
/// UI-sized, while its camera (+0x1a4e0, size at +0x1ac00) has the native size. These read the camera's size instead.
const MAP_CAM_SIZE: [(usize, &str, &str); 5] = [
    (0x2A7D60B, "c5fb10b1449a0100", "c5fb10b100ac0100"), // project 0x2a7d600: px / size
    (0x2A7D664, "c5fb1081449a0100", "c5fb108100ac0100"), // unproject 0x2a7d660: units * size
    (0x2A7D822, "c5f25e89449a0100", "c5f25e8900ac0100"), // pick 0x2a7d690, 2D branch: x / w
    (0x2A7D82E, "c5ea5e91489a0100", "c5ea5e9104ac0100"), // ... y / h
    (0x22C76D2, "488b80449a0100", "488b8000ac0100"),     // visible area 0x22c76a0: unprojects (0, 0) and (w, h)
];

fn pause_map(a: &mut Asm, p: &mut Vec<Patch>, (w, h): (u32, u32), (sw, sh): (u32, u32)) {
    let pair = |x: u32, y: u32| (x as f32).to_bits() as u64 | ((y as f32).to_bits() as u64) << 32;
    let mut hook = |a: &mut Asm, (site, bytes): (usize, &str)| {
        let mut j = vec![0xe9];
        j.extend(rel(a.at + a.c.len(), site + 5));
        j.resize(bytes.len() / 2, 0x90);
        p.push((site, hex(bytes), j));
    };
    // The original vinsertps, then xmm0 / xmm6 low pair (sw, sh) -> (w, h) without the UI plane; with it keep
    // (sw, sh) unless SETTINGS_APPLY is detoured (uiResolution kept at 3840x2160), then map to (3840, 2160).
    for (site, x, sx, set, done) in [
        (MAP_CAM, 0, "cam_s", "cam_set", "cam_done"),
        (MAP_OVERLAYS, 6, "ovl_s", "ovl_set", "ovl_done"),
    ] {
        hook(a, site);
        a.b(site.1).b("9c5051").b(if x == 0 { "c4e1f97ec0" } else { "c4e1f97ef0" }) // pushfq; push rax; push rcx; vmovq rax, xmm
            .b("48b9").c.extend(pair(sw, sh).to_le_bytes());
        a.b("4839c8").j("0f85", done) // cmp rax, rcx; jne done
            .cmp0(SERIES_S_UI).j("0f85", sx)
            .b("48b8").c.extend(pair(w, h).to_le_bytes());
        a.j("e9", set).l(sx).cmp_b(SETTINGS_APPLY, 0x41).j("0f84", done)
            .b("48b8").c.extend(pair(3840, 2160).to_le_bytes());
        a.l(set).b(if x == 0 { "c4e3f922c000" } else { "c4e3c922f000" }).l(done).b("59589d").b("e9").to(site.0 + site.1.len() / 2);
    }
    // Store: UI px -> 16:9-stage px (3840x2160, shown at scale s and offset o). Map renderer and readers: stage px -> camera px.
    hook(a, CURSOR_X);
    a.b("c5fa100b").j("c5f25c0d", "map_ox").j("c5f2590d", "map_is").b("488db740010000").b("e9").to(CURSOR_X.0 + 11);
    hook(a, CURSOR_Y);
    a.b("c5fa104b04").j("c5f25c0d", "map_oy").j("c5f2590d", "map_is").b("e9").to(CURSOR_Y.0 + 5);
    hook(a, CURSOR_DRAW);
    // Camera px = stage px + offset, times (w/sw, h/sh) without the UI plane; with it keep UI px unless
    // uiResolution is kept at 3840x2160.
    a.b("c5fb1006").j("c5f85905", "map_s").j("c5f85805", "map_o").b("9c").cmp0(SERIES_S_UI).j("0f85", "draw_s")
        .j("c5f85905", "map_f").j("e9", "draw_done")
        .l("draw_s").cmp_b(SETTINGS_APPLY, 0x41).j("0f84", "draw_done").j("c5f85905", "map_fs")
        .l("draw_done").b("9d").b("488d542440c5f82902").b("e9").to(CURSOR_DRAW.0 + 13);
    const READ_S: [(&str, &str); 5] = [
        ("rd_s0", "rd_d0"), ("rd_s1", "rd_d1"), ("rd_s2", "rd_d2"), ("rd_s3", "rd_d3"), ("rd_s4", "rd_d4"),
    ];
    for (i, (site, bytes, x, cam)) in CURSOR_READS.into_iter().enumerate() {
        hook(a, (site, bytes));
        a.b(bytes).j(if x == 0 { "c5f85905" } else { "c5c85935" }, "map_s").j(if x == 0 { "c5f85805" } else { "c5c85835" }, "map_o");
        if cam {
            let mul = if x == 0 { "c5f85905" } else { "c5c85935" };
            a.b("9c").cmp0(SERIES_S_UI).j("0f85", READ_S[i].0)
                .j(mul, "map_f").j("e9", READ_S[i].1)
                .l(READ_S[i].0).cmp_b(SETTINGS_APPLY, 0x41).j("0f84", READ_S[i].1).j(mul, "map_fs")
                .l(READ_S[i].1).b("9d");
        }
        a.b("e9").to(site + 8);
    }
    // The overlay movies are created UI-sized before the map gets its window and the size setter above runs only on a
    // later resize: when MAP_WINDOW (rcx = map) leaves the map with the scaled UI size, its two overlay wrappers
    // (map+0x198f0 +0x38 / +0x90) still at that size get the target map size and their viewport re-applied (+0xcc |= 0x40).
    hook(a, MAP_WINDOW);
    a.b("53").b("4889cb").b("4883ec20").j("e8", "mw_orig") // push rbx; mov rbx, rcx; sub rsp, 0x20; call original
        .b("4c8b93349a0100").b("49bb").c.extend(pair(sw, sh).to_le_bytes()); // mov r10, [rbx+0x19a34]; mov r11, (sw, sh)
    a.b("4d39da").j("0f85", "mw_done") // cmp r10, r11; jne done
        .b("48ba").c.extend(pair(w, h).to_le_bytes());
    a.cmp0(SERIES_S_UI).j("0f84", "mw_set")
        .cmp_b(SETTINGS_APPLY, 0x41).j("0f84", "mw_done")
        .b("48ba").c.extend(pair(3840, 2160).to_le_bytes());
    a.l("mw_set");
    for (off, next) in [("28990100", "mw_n1"), ("80990100", "mw_done")] {
        a.b("488b8b").b(off).b("4885c9").j("0f84", next) // mov rcx, [rbx+0x198f0+0x38 / 0x90]; test rcx, rcx; jz
            .b("4c3999a0000000").j("0f85", next) // cmp [rcx+0xa0], r11; jne
            .b("488991a0000000").b("488991a8000000").b("8089cc00000040"); // mov [rcx+0xa0], rdx; mov [rcx+0xa8], rdx; or byte [rcx+0xcc], 0x40
        if next == "mw_n1" {
            a.l("mw_n1");
        }
    }
    a.l("mw_done").b("4883c4205bc3") // add rsp, 0x20; pop rbx; ret
        .l("mw_orig").b(MAP_WINDOW.1).b("e9").to(MAP_WINDOW.0 + MAP_WINDOW.1.len() / 2);
    p.extend(MAP_CAM_SIZE.iter().map(|&(at, old, new)| (at, hex(old), hex(new))));
    let (ox, oy) = (((sw as f64 - sh as f64 * 16.0 / 9.0) / 2.0).max(0.0), ((sh as f64 - sw as f64 * 9.0 / 16.0) / 2.0).max(0.0));
    a.c.resize((a.c.len() + 15) & !15, 0xcc);
    a.l("map_o").l("map_ox").c.extend(f32b(ox));
    a.l("map_oy").c.extend(f32b(oy));
    a.c.extend([0; 8]);
    a.l("map_f");
    for v in [w as f64 / sw as f64, h as f64 / sh as f64, 1.0, 1.0] {
        a.c.extend(f32b(v));
    }
    a.l("map_fs");
    for v in [3840.0 / sw as f64, 2160.0 / sh as f64, 1.0, 1.0] {
        a.c.extend(f32b(v));
    }
    // Below 16:9 (or a UI under 2160 high) the stage is shown smaller than 3840x2160: the cursor ring sat at s x its spot.
    let s = (sw as f64).min(sh as f64 * 16.0 / 9.0) / 3840.0;
    a.l("map_s");
    for v in [s, s, 1.0, 1.0] {
        a.c.extend(f32b(v));
    }
    a.l("map_is").c.extend(f32b(1.0 / s));
}

/// Everything one start writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patches {
    /// The edits of the title's image, each with the bytes expected there.
    pub image: Vec<Patch>,
    /// The HUD page's bytes, for [`HUD_MEM`] bytes of ours at the RVA given to [`patch_list`]; empty where the
    /// output needs no UI scale ([`hud_k`] is `None`).
    pub hud_page: Vec<u8>,
}

/// The edits for a `res` output. `hud_at` is the RVA of [`HUD_MEM`] zeroed bytes of ours above the image, in
/// reach of a 32-bit displacement from all of it; `menu_state` the address of four zeroed pointer-sized words
/// that live as long as the process. `Err`: the RVAs whose bytes are not the expected ones (empty: unreadable).
pub fn patch_list(res: (u32, u32), hud_at: usize, menu_state: usize, read: Read) -> Result<Patches, Vec<usize>> {
    let (rx, ry) = res;
    let mut p = resolution(res, ui_size(res), read).ok_or_else(Vec::new)?;
    let cave = fit_cave();
    p.push((FIT_CAVE, vec![0; cave.len()], cave));
    let call = |to: usize| [vec![0xe8], rel(to, FIT_HOOK + 5).to_vec()].concat();
    p.push((FIT_HOOK, call(DESIGN_GETTER), call(FIT_CAVE)));
    p.extend(loading_art());
    let mut hud_page = Vec::new();
    if let Some(k) = hud_k(res) {
        // The submenus are laid out at the HUD's factor.
        let menu = (k > 1.001).then(|| menu_cave(rx, ry, k, menu_state));
        if let Some(cave) = &menu {
            p.push((MENU_CAVE, vec![0; cave.len()], cave.clone()));
        }
        let (code, mut sites) = hud_stubs(rx, ry, k, hud_at);
        hud_page = code;
        p.append(&mut sites);
        if menu.is_some() {
            let mut j = vec![0xe9];
            j.extend(rel(MENU_CAVE, SETVP + 5));
            j.push(0x90);
            p.push((SETVP, hex("56574883ec68"), j));
        }
    }
    let bad: Vec<usize> = p.iter().filter(|(at, old, _)| read(*at, old.len()).as_ref() != Some(old)).map(|x| x.0).collect();
    if bad.is_empty() { Ok(Patches { image: p, hud_page }) } else { Err(bad) }
}

/// The build these lists are for: the PE header's (TimeDateStamp, SizeOfImage).
pub const BUILD: (u32, u32) = (0x6AF7_83D4, 0xB06_D000);

/// (TimeDateStamp, SizeOfImage) from a mapped image's PE header.
pub fn image_id(read: Read) -> Option<(u32, u32)> {
    let u32_at = |rva: usize| read(rva, 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let pe = u32_at(0x3c)? as usize;
    (read(pe, 4)? == b"PE\0\0").then_some(())?;
    Some((u32_at(pe + 8)?, u32_at(pe + 0x50)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that has, at every RVA, the bytes the lists expect there: the lists as an unpatched title gives them.
    fn stock(res: (u32, u32), hud_at: usize) -> Patches {
        let table: Vec<u8> = [1.0f32, 1.5, 1.7777778, 1.3333334, 1.6, 1.25, 2.3333333, 3.5555556].iter().flat_map(|v| v.to_le_bytes()).collect();
        let presets = [(1280u32, 720u32), (1664, 936), (1920, 1080), (2560, 1440), (3840, 2160)];
        let first = |at: usize, n: usize| -> Option<Vec<u8>> {
            if at == ASPECT_TABLE {
                return Some(table.clone());
            }
            if (PRESET_TABLE..PRESET_TABLE + 80).contains(&at) {
                let (w, h) = presets[(at - PRESET_TABLE) / 16];
                return Some([w.to_le_bytes(), h.to_le_bytes(), 60u32.to_le_bytes(), 1u32.to_le_bytes()].concat());
            }
            Some(vec![0; n])
        };
        let Err(_) = patch_list(res, hud_at, 0x1000, &first) else { panic!("zeros are not the title's code") };
        // Second pass: answer each site with what the list expects.
        let want = std::cell::RefCell::new(std::collections::HashMap::<usize, Vec<u8>>::new());
        let mut list = resolution(res, ui_size(res), &first).unwrap();
        list.extend(loading_art());
        list.push((FIT_CAVE, vec![0; fit_cave().len()], vec![]));
        list.push((FIT_HOOK, [vec![0xe8], rel(DESIGN_GETTER, FIT_HOOK + 5).to_vec()].concat(), vec![]));
        if let Some(k) = hud_k(res) {
            list.extend(hud_stubs(res.0, res.1, k, hud_at).1);
            list.push((SETVP, hex("56574883ec68"), vec![]));
        }
        for (at, old, _) in list {
            want.borrow_mut().insert(at, old);
        }
        let read = |at: usize, n: usize| want.borrow().get(&at).cloned().filter(|b| b.len() == n).or_else(|| first(at, n));
        patch_list(res, hud_at, 0x1000, &read).unwrap()
    }

    const HUD_AT: usize = 0xB10_0000;

    #[test]
    fn the_ui_is_laid_out_at_4k_proportions_in_the_pictures_shape() {
        assert_eq!(hud_k((3440, 1440)), Some(1.5));
        assert_eq!(ui_size((3440, 1440)), (5160, 2160));
        assert_eq!(ui_size((2560, 1080)), (5120, 2160));
        assert_eq!(ui_size((5120, 1440)), (7680, 2160));
        assert_eq!(hud_k((3840, 2160)), None, "4K 16:9: the UI as it is");
        assert_eq!(ui_size((3840, 2160)), (3840, 2160));
        assert_eq!(hud_k((5120, 2160)), Some(1.01), "4K lines off 16:9: the scaled path, 1% smaller");
        assert_eq!(ui_size((5120, 2160)), (5171, 2182));
        assert_eq!(hud_k((7680, 1080)), Some(2.0), "32:9 at 1080 lines: 15360 wide, inside the 16384 limit");
        assert_eq!(hud_k((1440, 1080)), Some(3840.0 / 1440.0), "4:3: 3840 wide, not 2160 high");
        for res in [(2560, 1080), (3440, 1440), (3840, 1600), (3840, 1080), (5120, 1440), (5120, 2160), (2560, 1600)] {
            let (w, h) = ui_size(res);
            let (want, got) = (f64::from(res.0) / f64::from(res.1), f64::from(w) / f64::from(h));
            assert!((want - got).abs() < 0.002, "{res:?}: UI {w}x{h}");
            assert!(w >= res.0 && h >= res.1, "{res:?}: UI {w}x{h} smaller than the picture");
        }
    }

    #[test]
    fn the_camera_takes_the_nearest_aspect_or_its_own_in_entry_five() {
        let table = [1.0f32, 1.5, 1.7777778, 1.3333334, 1.6, 1.25, 2.3333333, 3.5555556];
        assert_eq!(aspect_entry(&table, 16.0 / 9.0), (2, false));
        assert_eq!(aspect_entry(&table, 21.0 / 9.0), (6, false));
        assert_eq!(aspect_entry(&table, 32.0 / 9.0), (7, false));
        assert_eq!(aspect_entry(&table, 3440.0 / 1440.0), (5, true), "2.389 is no entry: it replaces 1.25");
        assert_eq!(aspect_entry(&table, 2560.0 / 1080.0), (5, true));
    }

    #[test]
    fn the_fov_factor_and_the_camera_calls_read_the_chosen_entry() {
        let p = stock((3440, 1440), HUD_AT).image;
        let entry = ASPECT_TABLE + 4 * 5;
        let new_at = |at: usize| p.iter().find(|x| x.0 == at).unwrap().2.clone();
        assert_eq!(new_at(ASPECT_TABLE + 0x14), (3440f32 / 1440f32).to_le_bytes());
        assert_eq!(new_at(FOV_ASPECT_DISP), rel(entry, FOV_ASPECT_DISP + 4));
        assert_eq!(new_at(STUB)[4..8], rel(entry, STUB + 8));
        for c in CAMERA_ASPECT_CALLS {
            assert_eq!(new_at(c + 1), rel(STUB, c + 5), "{c:#x}");
        }
        assert_eq!(new_at(FALLBACK), [3440f32.to_le_bytes(), 1440f32.to_le_bytes()].concat());
        let out = new_at(OUTPUT_AT);
        assert_eq!((&out[1..5], &out[12..16]), (&3440u32.to_le_bytes()[..], &1440u32.to_le_bytes()[..]));
    }

    #[test]
    fn every_edit_keeps_its_length_and_stays_clear_of_the_forbidden_function() {
        for res in [(2560, 1080), (3440, 1440), (5120, 1440), (5120, 2160), (3840, 1600), (2560, 1600)] {
            let all = stock(res, HUD_AT);
            assert!(!all.hud_page.is_empty() && all.hud_page.len() <= HUD_MEM, "{res:?}");
            // The scaled UI size sits at +0x20 of the page.
            let (uw, uh) = ui_size(res);
            assert_eq!(all.hud_page[0x20..0x28], [uw.to_le_bytes(), uh.to_le_bytes()].concat());
            let mut spans: Vec<(usize, usize)> = Vec::new();
            for (at, old, new) in &all.image {
                assert_eq!(old.len(), new.len(), "{at:#x}");
                assert!(!old.is_empty());
                // 0x1404B0330 (player_ped_from_index, 15 bytes) is never touched.
                assert!(at + old.len() <= 0x4B_0330 || *at >= 0x4B_0340, "{at:#x}");
                assert!(at + old.len() <= BUILD.1 as usize, "{at:#x} outside the image");
                spans.push((*at, at + old.len()));
            }
            spans.sort();
            assert!(spans.windows(2).all(|w| w[0].1 <= w[1].0), "{res:?}: two edits overlap");
        }
    }

    #[test]
    fn a_16_9_4k_output_gets_no_hud_page_and_no_menu_hook() {
        let all = stock((3840, 2160), HUD_AT);
        assert!(all.hud_page.is_empty());
        assert!(!all.image.iter().any(|x| x.0 == SETVP || x.0 == HUD_UPDATE || x.0 == MENU_CAVE));
    }

    #[test]
    fn no_capacity_site_is_in_the_lists() {
        // The heaps' rows, the page pool's counts, the target allocator's branch and the back-buffer block:
        // `apps/larp` hooks' own.
        let capacity = [0x6186250 + 8 + 16, 0x6186250 + 0x50 + 8 + 16, 0x1d488ac, 0x193e1e3, 0x193e202, 0x247ad45, 0x247ad4a];
        for res in [(3440, 1440), (5120, 2160)] {
            assert!(!stock(res, HUD_AT).image.iter().any(|p| capacity.contains(&p.0)));
        }
    }

    #[test]
    fn code_that_differs_is_named_and_nothing_is_returned() {
        let Err(bad) = patch_list((3440, 1440), HUD_AT, 1, &|_, n| Some(vec![0x90; n])) else { panic!() };
        assert!(bad.contains(&OUTPUT_AT) && bad.contains(&HOOK) && bad.len() > 80);
        let Err(bad) = patch_list((3440, 1440), HUD_AT, 1, &|_, _| None) else { panic!() };
        assert!(bad.is_empty(), "unreadable");
    }

    #[test]
    fn the_caves_fit_the_text_tail_in_order() {
        assert!(CAVE + ui_cave(3440.0, 1440.0).len() <= STUB && STUB + 9 <= FIT_CAVE);
        assert!(FIT_CAVE + fit_cave().len() <= SHOWALL_CAVE);
        assert!(SHOWALL_CAVE + showall_cave().0.len() <= MENU_CAVE);
        let c = menu_cave(3440, 1440, 1.5, 0x1122_3344_5566_7788);
        assert!(MENU_CAVE + c.len() <= TEXT_TAIL_END);
        assert_eq!(&c[c.len() - 11..c.len() - 5], &hex("56574883ec68")[..]);
        assert!(c.windows(4).any(|w| w == 1.5f32.to_le_bytes()));
    }

    #[test]
    fn the_build_is_read_from_the_header() {
        let mut img = vec![0u8; 0x200];
        img[0x3c] = 0x80;
        img[0x80..0x84].copy_from_slice(b"PE\0\0");
        img[0x88..0x8c].copy_from_slice(&BUILD.0.to_le_bytes());
        img[0xd0..0xd4].copy_from_slice(&BUILD.1.to_le_bytes());
        let read = |rva: usize, n: usize| img.get(rva..rva + n).map(|b| b.to_vec());
        assert_eq!(image_id(&read), Some(BUILD));
    }
}
