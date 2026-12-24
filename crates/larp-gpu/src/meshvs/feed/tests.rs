//! The look-up table, the job list, and the step itself on the software adapter: made-up
//! meshes and lists, drawn by calls of all the ways the title's programs look their groups up,
//! give the index data and the records the same look-up written here in Rust gives.
//!
//! On the software adapter alone: the step's card writes the sizes of draws and dispatches.

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use super::*;

#[test]
fn the_table_of_look_ups_is_whole() {
    let word = |at: usize| u32::from_le_bytes(LAYOUTS[at..at + 4].try_into().unwrap()) as usize;
    let (kinds, programs) = (word(0), word(4));
    assert_eq!(LAYOUTS.len(), 8 + 8 * kinds + 9 * programs);
    assert!((1..=256).contains(&kinds) && programs > 8_000);
    let hashes: Vec<u64> = LAYOUTS[8 + 8 * kinds..][..8 * programs].as_chunks::<8>().0.iter().map(|b| u64::from_le_bytes(*b)).collect();
    assert!(hashes.is_sorted_by(|a, b| a < b));
    for h in &hashes {
        let l = layout(&format!("{h:016x}")).expect("a program of the table");
        assert!(matches!(l.constant, 12..=14) && matches!(l.mesh.0, 8 | 9) && l.mesh.1 < 8, "{h:016x}: {l:?}");
        assert_eq!(l.offsets.is_some(), l.flags & COPIES != 0);
        assert_eq!(l.constants.is_some(), l.flags & OFFSETS != 0);
    }
    assert_eq!(layout("0000000000000000"), None);
    assert_eq!(layout("ffffffffffffffff"), None);
    assert_eq!(layout("3a087a87f2a2ad3"), None);
    // (read by hand in its listing)
    let read = Layout { constant: 13, mesh: (9, 4), offsets: Some(86), constants: Some(50), flags: INSTANCED | VIEWS | OFFSETS | COPIES };
    assert_eq!(layout("3a087a87f2a2ad3c"), Some(read));
}

/// The far trees have a vertex form with `LARP_SHADER_LANE_LOOP=mesh2` only, and so came to the
/// table after the others (12-23, each look-up followed in its listing).
#[test]
fn the_far_trees_have_a_look_up() {
    let read = Layout { constant: 13, mesh: (9, 3), offsets: Some(86), constants: None, flags: INSTANCED | COPIES };
    for hash in ["c89489afd89ee7f0", "45f081396c2c59ba"] {
        assert_eq!(layout(hash), Some(read), "{hash}");
    }
    // (what their calls' constants say in the recorded frames)
    let needs = read.needs(0b111 << 27).expect("their calls are followed");
    assert!(needs.offsets && !needs.constants);
}

const ALL: u8 = INSTANCED | VIEWS | OFFSETS | COPIES;

fn way(flags: u8) -> Layout {
    let some = |flag: u8| (flags & flag != 0).then_some(0);
    Layout { constant: 13, mesh: (9, 0), offsets: some(COPIES), constants: some(OFFSETS), flags }
}

#[test]
fn a_call_needs_what_its_constant_says() {
    let needs = |constant, offsets, constants| Some(Needs { constant, offsets, constants });
    let (view, word) = (LISTED | 0x1234, LISTED | BY_OFFSET | 0x1234);
    let copies = 3 << 29 | word;
    for (flags, c, want) in [
        (0, 0x55, needs(0, false, false)),
        (0, view, needs(0, false, false)),
        (0, word, needs(0, false, false)),
        (0, copies, None),
        (VIEWS, 0x55, needs(0, false, false)),
        (VIEWS, view, needs(view, false, false)),
        (VIEWS, word, None),
        (INSTANCED | COPIES, word, needs(0, false, false)),
        (INSTANCED | COPIES, copies, needs(copies, true, false)),
        (ALL, word, needs(word, true, true)),
        (ALL, copies, needs(copies, true, true)),
        // copies without the word that counts them, or a word bit without a list: never read
        (ALL, 3 << 29 | view, None),
        (ALL, 3 << 29, None),
        (ALL, BY_OFFSET, None),
    ] {
        assert_eq!(way(flags).needs(c), want, "{flags:#x} {c:#x}");
    }
}

/// A row of numbers that look random, the same every run.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u32) -> u32 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) % u64::from(n)) as u32
    }
}

struct Mesh {
    words: Vec<u32>,
    meshlets: u32,
    single: bool,
}

impl Mesh {
    fn new(rng: &mut Rng, meshlets: u32, most: u32) -> Mesh {
        let data = 4 * meshlets + 3;
        let mut words = vec![meshlets | rng.below(1 << 15) << 17, 0, 0];
        words.resize(data as usize, rng.0 as u32);
        let mut list = 0;
        for i in 0..meshlets {
            let (vertices, triangles) = (3 + rng.below(most / 2), 1 + rng.below(most));
            let to = list + rng.below(3);
            list = to + triangles;
            let vertex_list = rng.below(1 << 17);
            words[4 * i as usize + 3] = (vertices - 1) | (triangles - 1) << 7 | (vertex_list >> 16) << 14 | (to >> 16) << 15 | rng.below(1 << 16) << 16;
            words[4 * i as usize + 4] = (vertex_list & 0xffff) | (to & 0xffff) << 16;
            words.resize((data + list) as usize, 0xffff_ffff);
            for t in 0..triangles {
                // (one triangle in twenty names a corner past the vertices: not drawn)
                let past = u32::from(rng.below(20) == 0);
                let mut corner = || (rng.below(vertices) + past * vertices).min(127);
                words[(data + to + t) as usize] = corner() | corner() << 7 | corner() << 14 | 0xaa << 21;
            }
        }
        words[1] = list;
        Mesh { words, meshlets, single: meshlets == 1 }
    }

    /// The index data of group `g` of a call, the look-up the step's shader has, and how many of its slots it fills.
    fn group(&self, g: u32, flags: u8, c: u32, word: Option<u32>, element: &dyn Fn(u32) -> Option<u32>) -> ([[u32; 3]; 128], u32) {
        let shift = c >> 29;
        let number = g << shift;
        let count = word.map_or(0, |w| w >> 15);
        let copies = if shift != 0 { (number + (1 << shift)).min(count).saturating_sub(number) } else { 1 };
        let follows = flags & (VIEWS | OFFSETS) != 0;
        let chosen = match word {
            _ if !follows || c & LISTED == 0 => None,
            Some(w) if w & 0x7fff == 0x7fff => None,
            Some(w) => element((w & 0x7fff) * 16 + if shift != 0 { number.min(count.wrapping_sub(1)) } else { number }),
            None => element((c >> 6 & 0x1f_fff0) + number),
        };
        let meshlet = match chosen.filter(|e| e >> 31 == 0) {
            Some(e) => e & 0xffff,
            None if flags & INSTANCED != 0 => number % self.meshlets,
            None => number,
        };
        let i = if meshlet < self.meshlets { meshlet as usize } else { 0 };
        let (a, b) = (self.words[4 * i + 3], self.words[4 * i + 4]);
        let (vertices, triangles) = ((a & 127) + 1, (a >> 7 & 127) + 1);
        let list = 4 * self.meshlets + 3 + ((a << 1 & 0x1_0000) | b >> 16);
        let slots = std::array::from_fn(|t| {
            let t = t as u32;
            let copy = if shift != 0 { t / triangles } else { 0 };
            if t >= copies * triangles {
                return [g << 7; 3];
            }
            let w = self.words[(list + t - copy * triangles) as usize];
            let corners = [w & 127, w >> 7 & 127, w >> 14 & 127].map(|c| c + copy * vertices);
            if corners.iter().any(|&c| c >= copies * vertices) { [g << 7; 3] } else { corners.map(|c| g << 7 | c) }
        });
        (slots, (copies * triangles).min(128))
    }
}

fn upload(device: &ID3D12Device, words: &[u32]) -> ID3D12Resource {
    crate::meshvs::fixed::buffer(device, words).expect("an upload buffer")
}

fn address(buffer: &ID3D12Resource) -> u64 {
    // SAFETY: a plain query of a live buffer.
    unsafe { buffer.GetGPUVirtualAddress() }
}

fn start(heap: &ID3D12DescriptorHeap) -> D3D12_GPU_DESCRIPTOR_HANDLE {
    // SAFETY: a plain query of a live, shader-visible heap.
    unsafe { heap.GetGPUDescriptorHandleForHeapStart() }
}

/// The tests' turn on the software adapter: one at a time. With two of them on it at once, Windows'
/// software renderer sometimes read a null pointer while it compiled the step for the second
/// (`d3d10warp.dll`, in `ExecuteCommandLists`; 3 of 13 whole runs, 12-23). Taken before the device.
fn turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock().unwrap_or_else(|e| e.into_inner())
}

/// The software adapter, with the debug layer where this PC has it.
fn software() -> Option<ID3D12Device> {
    // SAFETY: plain creation.
    unsafe {
        // `LARP_TEST_AGILITY=1`: the runtime and debug layer in `D3D12\\` beside the test program,
        // for the whole process: this test alone then (Windows takes it in developer mode).
        if std::env::var("LARP_TEST_AGILITY").is_ok_and(|v| v == "1") {
            let mut sdk: Option<ID3D12SDKConfiguration> = None;
            D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut sdk).expect("the runtime's configuration");
            let sdk = sdk.expect("the runtime's configuration");
            sdk.SetSDKVersion(620, windows::core::s!(".\\D3D12\\")).expect("the runtime beside the test program");
        }
        let mut debug: Option<ID3D12Debug> = None;
        match D3D12GetDebugInterface(&mut debug) {
            Ok(()) => debug.expect("the debug layer").EnableDebugLayer(),
            Err(e) => println!("no debug layer: {e}"),
        }
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let adapter: IDXGIAdapter = factory.EnumWarpAdapter().ok()?;
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
        let device = device?;
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS12, (&raw mut options).cast(), size_of_val(&options) as u32).ok()?;
        options.EnhancedBarriersSupported.as_bool().then_some(device)
    }
}

/// The debug layer's warnings and errors so far.
fn said(device: &ID3D12Device) -> Vec<String> {
    let Ok(info) = device.cast::<ID3D12InfoQueue>() else { return Vec::new() };
    // SAFETY: a message is read into memory of the size the queue names.
    unsafe {
        let texts = (0..info.GetNumStoredMessages())
            .filter_map(|k| {
                let mut len = 0;
                info.GetMessage(k, None, &mut len).ok()?;
                let mut m = vec![0u64; len.div_ceil(8)];
                let m = m.as_mut_ptr().cast::<D3D12_MESSAGE>();
                info.GetMessage(k, Some(m), &mut len).ok()?;
                let text = std::slice::from_raw_parts((*m).pDescription.cast::<u8>(), (*m).DescriptionByteLength);
                ((*m).Severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0).then(|| String::from_utf8_lossy(text).into_owned())
            })
            .collect();
        info.ClearStoredMessages();
        texts
    }
}

const SLOTS: u32 = 2_048;
const NULL_SLOT: u32 = 2_000;
const MOST: u32 = crate::meshvs::MOST_GROUPS;
const HEAP_VIEW: u32 = 2_001;

/// Runs one step of `calls` calls with room for `room` groups and compares all it writes.
fn step_matches(device: &ID3D12Device, step: &Step, seed: u64, calls: u32, room: u32) -> (u32, u32) {
    let mut rng = Rng(seed);
    // SAFETY: plain creation.
    let heap: ID3D12DescriptorHeap = unsafe {
        device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: SLOTS,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })
    }
    .expect("a view heap");
    let mut shifts = vec![0u32; SLOTS as usize];
    let mut kept = Vec::new();
    let view = |slot: u32, buffer: Option<&ID3D12Resource>, raw: bool, first: u64, count: u32| {
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: if raw { DXGI_FORMAT_R32_TYPELESS } else { DXGI_FORMAT_R32_UINT },
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: first,
                    NumElements: count,
                    StructureByteStride: 0,
                    Flags: if raw { D3D12_BUFFER_SRV_FLAG_RAW } else { D3D12_BUFFER_SRV_FLAG_NONE },
                },
            },
        };
        // SAFETY: a slot of the test's heap; the view lies in the buffer.
        unsafe {
            let size = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: heap.GetCPUDescriptorHandleForHeapStart().ptr + slot as usize * size };
            device.CreateShaderResourceView(buffer, Some(&desc), at);
        }
    };
    for slot in 0..SLOTS {
        view(slot, None, false, 0, 1);
    }
    // Title memory read in place: a mesh now and then lies in it.
    let mut title: Vec<u32> = vec![0x7777_7777; 64];
    let mut next = 1_024;
    // A raw view begins on 16 bytes, up to 12 before what it shows.
    let mut raw = |rng: &mut Rng, words: &[u32], title: &mut Vec<u32>, shifts: &mut Vec<u32>, kept: &mut Vec<ID3D12Resource>| {
        if rng.below(4) == 0 {
            title.resize(title.len().next_multiple_of(4), 0x3333_3333);
            let at = title.len() as u32 / 4;
            title.extend_from_slice(words);
            return 1 << 31 | at;
        }
        let shift = rng.below(4);
        let mut all = vec![0xdddd_dddd; shift as usize];
        all.extend_from_slice(words);
        let buffer = upload(device, &all);
        view(next, Some(&buffer), true, 0, all.len() as u32);
        shifts[next as usize] = 4 * shift;
        kept.push(buffer);
        next += 1;
        next - 1
    };
    // The lists: element words of a meshlet and an instance, or a refusal.
    let list_slots = [3u32, 7, 77];
    let lists: Vec<Vec<u32>> = list_slots.iter().map(|_| vec![0; 9_000]).collect();
    let mut lists = lists;
    let mut meshes: Vec<Mesh> = Vec::new();
    let mut mesh_words = Vec::new();
    for k in 0..24 {
        let mesh = if k % 3 == 0 { Mesh::new(&mut rng, 1, 8 + 8 * (k % 4)) } else { let n = 1 + rng.below(40); Mesh::new(&mut rng, n, 128) };
        mesh_words.push(raw(&mut rng, &mesh.words, &mut title, &mut shifts, &mut kept));
        meshes.push(mesh);
    }
    let mut offsets: Vec<u32> = Vec::new();
    let mut held: [Vec<u32>; 2] = [vec![0; 4], vec![0; 4]];
    struct Call {
        mesh: usize,
        flags: u8,
        needs: Needs,
        groups: u32,
        count: (bool, usize, u32),
        word: Option<u32>,
        list: usize,
    }
    let mut made: Vec<Call> = Vec::new();
    let mut free = [0u32; 3];
    let (mut offset_calls, mut copy_calls) = (0, 0);
    for k in 0..calls {
        let flags = [0, INSTANCED, VIEWS, INSTANCED | VIEWS, INSTANCED | COPIES, ALL][k as usize % 6];
        let l = way(flags);
        let (c, m, list) = loop {
            // (every third mesh has one meshlet, and only those are drawn in copies)
            let m = rng.below(meshes.len() as u32) as usize;
            let m = if flags & COPIES != 0 && rng.below(2) == 0 { m - m % 3 } else { m };
            let shift = if meshes[m].single { 1 + rng.below(3) } else { 0 };
            let place = rng.below(1 << 10);
            let c = match rng.below(7) {
                0 => place,
                1 => LISTED | list_slots[place as usize % 2],
                2 => LISTED | BY_OFFSET,
                _ => shift << 29 | LISTED | BY_OFFSET,
            };
            if l.needs(c).is_some() {
                break (c, m, if c & BY_OFFSET != 0 { 2 } else { place as usize % 2 });
            }
        };
        let groups = match rng.below(12) { 0 => 0, 1 => 1 + rng.below(300), _ => 1 + rng.below(12) };
        let shift = c >> 29;
        let elements = groups << shift;
        let base = free[list].next_multiple_of(16);
        let mut c = c;
        let mut word = None;
        if c & LISTED != 0 {
            if (base + elements) as usize > lists[list].len() {
                lists[list].resize((base + elements) as usize, 0);
            }
            free[list] = base + elements;
            for e in 0..elements {
                lists[list][(base + e) as usize] = if rng.below(15) == 0 { 0xffff_ffff } else { rng.below(0x7fff) << 16 | rng.below(meshes[m].meshlets) };
            }
            if c & BY_OFFSET != 0 {
                // (an instance count that ends inside the last group; now and then no list)
                let count = elements.saturating_sub(if shift != 0 { rng.below(1 << shift) } else { 0 });
                let w = if rng.below(10) == 0 { 0x7fff } else { base / 16 } | count << 15;
                offsets.push(w);
                c |= offsets.len() as u32 - 1;
                word = Some(w);
                offset_calls += 1;
                copy_calls += u32::from(shift != 0);
            } else {
                c |= base << 6;
            }
        }
        let needs = l.needs(c).expect("as above");
        let word = word.filter(|_| needs.offsets);
        // Half of the calls state their count here, the others in one of two buffers, some of
        // them as a record nothing has filled.
        let count = if rng.below(2) == 0 { (true, 0, groups) } else {
            let b = usize::from(k % 97 > 60);
            held[b].push(if groups == 0 { u32::MAX } else { groups });
            (false, b, 4 * (held[b].len() as u32 - 1))
        };
        made.push(Call { mesh: m, flags, needs, groups, count, word, list });
    }
    assert!(offset_calls > calls / 10 && copy_calls > calls / 20, "of {calls} calls {offset_calls} by offset, {copy_calls} of copies");
    let offsets_word = raw(&mut rng, &offsets, &mut title, &mut shifts, &mut kept);
    let mut constants = vec![0x1111_1111u32; 520];
    constants[0x7f8 / 4] = 0xa800_0000 | list_slots[2];
    let constants_word = raw(&mut rng, &constants, &mut title, &mut shifts, &mut kept);
    for (list, slot) in lists.iter().zip(list_slots) {
        let buffer = upload(device, list);
        view(slot, Some(&buffer), false, 0, list.len() as u32);
        kept.push(buffer);
    }
    let title = upload(device, &title);
    // SAFETY: a plain query.
    let title_words = unsafe { title.GetDesc() }.Width as u32 / 4;
    view(HEAP_VIEW, Some(&title), true, 0, title_words);
    kept.push(title);
    let shifts = upload(device, &shifts);
    let held: Vec<ID3D12Resource> = held.iter().map(|h| upload(device, h)).collect();

    // The calls of two host lists, one after another call: their jobs lie in blocks of either.
    let at = HeapAt { title: 1, heap: heap.clone(), start: start(&heap), shifts: address(&shifts), null_slot: NULL_SLOT };
    let two = [OnList::default(), OnList::default()];
    let jobs: Vec<u32> = made
        .iter()
        .enumerate()
        .map(|(k, call)| {
            let count = if call.count.0 {
                Count::Direct(call.count.2)
            } else {
                Count::At { buffer: address(&held[call.count.1]), at: call.count.2, title: 0x1000 * (1 + call.count.1 as u64) + u64::from(call.count.2) }
            };
            let asked = Asked { program: seed, count, reads: [None; 3], constants: false, heap: 1, together: k % 3 == 0 };
            let job = two[k / 7 % 2].reserve(step, &asked, || Some(at.clone())).expect("a job");
            let words = [
                mesh_words[call.mesh],
                if call.needs.offsets { offsets_word } else { 0 },
                if call.needs.constants { constants_word } else { 0 },
            ];
            two[k / 7 % 2].write(step, job, words, call.needs.constant, &way(call.flags), count);
            job
        })
        .collect();
    let mut batch = Batch::new(&two[0].held(), Why::First).expect("the first list has a heap");
    for list in &two {
        list.out(step);
        assert_eq!(batch.refuses(&list.held(), true), None);
        batch.take(&list.held());
    }
    assert_eq!(batch.jobs, calls);
    let last = *jobs.iter().max().expect("some calls");
    // SAFETY: plain creation, recording, execution and read-back on the test's own device.
    unsafe {
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
            .unwrap();
        let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList7 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
        step.record(&list, &batch.heap, HEAP_VIEW, room, &batch.spans, batch.alone, &mut |w| crate::barriers::feed_wait(&list, w)).unwrap();
        // (in turns: this step's counters, and all of the index data, where it begins in it is not known)
        let counters = step.turns.as_ref().map_or(0, |t| u64::from(t.so_far.lock().unwrap().0.wrapping_sub(1) % TURNS) * TURN_BYTES);
        let whole = if step.turns.is_some() { RING_ROOM } else { room };
        let sizes = [STATE_BYTES, u64::from(last + 1) * RECORD_BYTES, u64::from(whole) * GROUP_BYTES];
        let mut back: Option<ID3D12Resource> = None;
        device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: sizes.iter().sum(),
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut back,
            )
            .unwrap();
        let back = back.unwrap();
        let mut to = 0;
        for ((from, at), size) in [(&step.state, counters), (&step.records, 0), (&step.corners, 0)].into_iter().zip(sizes) {
            list.CopyBufferRegion(&back, to, from, at, size);
            to += size;
        }
        list.Close().expect("the list closes");
        queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        queue.Signal(&fence, 1).unwrap();
        let event = CreateEventW(None, false, false, None).unwrap();
        fence.SetEventOnCompletion(1, event).unwrap();
        assert_eq!(WaitForSingleObject(event, 60_000).0, 0, "the step ran");
        let _ = CloseHandle(event);
        device.GetDeviceRemovedReason().expect("the device stands");
        let texts = said(device);
        assert!(texts.is_empty(), "the debug layer says: {texts:#?}");
        let mut at = std::ptr::null_mut();
        back.Map(0, None, Some(&mut at)).unwrap();
        let words = std::slice::from_raw_parts(at.cast::<u32>(), (to / 4) as usize);
        let (state, rest) = words.split_at(sizes[0] as usize / 4);
        let (records, corners) = rest.split_at(sizes[1] as usize / 4);
        // Where the step's groups begin in the index data.
        let base = state[7];
        assert!(step.turns.is_some() || base == 0);
        let corners = &corners[384 * base as usize..];
        let (mut drawn, mut refused, mut taken) = (0, 0, vec![false; room as usize]);
        for (k, call) in made.iter().enumerate() {
            let mut r = <[u32; 5]>::try_from(&records[5 * jobs[k] as usize..][..5]).unwrap();
            assert!(r[2] >= 384 * base || r[0] == 0, "record {k} begins in another step's index data");
            r[2] = r[2].wrapping_sub(384 * base);
            let mesh = &meshes[call.mesh];
            let element = |e: u32| lists[call.list].get(e as usize).copied();
            let group = |g: u32| mesh.group(g, call.flags, call.needs.constant, call.word, &element);
            let packed = step.look_up.is_some() && call.groups <= 256;
            let filled: u32 = (0..call.groups).map(|g| group(g).1).sum();
            // (a packed call without a triangle and one without room look the same here: by the start)
            if r[0] == 0 && !(packed && filled == 0) {
                refused += u32::from(call.groups != 0);
                continue;
            }
            let indices = if packed { 3 * filled } else { 384 * call.groups };
            assert_eq!((r[0], r[1], r[2] % 384, r[3], r[4]), (indices, 1, 0, 0, 0), "record {k}");
            let mut to = r[2] as usize;
            for g in 0..call.groups {
                let at = (r[2] / 384 + g) as usize;
                assert!(!std::mem::replace(&mut taken[at], true), "group {at} is two calls'");
                let (want, filled) = group(g);
                let want = &want.as_flattened()[..if packed { 3 * filled as usize } else { 384 }];
                assert_eq!(&corners[to..to + want.len()], want, "call {k} group {g}: flags {:#x} constant {:#x}", call.flags, call.needs.constant);
                to += want.len();
            }
            drawn += call.groups;
        }
        let asked: u32 = made.iter().map(|c| c.groups).sum();
        assert_eq!((state[0], state[2], state[3], state[4], state[6]), (asked, 1, 1, refused, calls));
        // The counters came back to the run's place.
        let number = step.ring.steps.lock().unwrap().0;
        assert_eq!(*step.ring.data.add((number % RING) as usize), <[u32; 8]>::try_from(state).unwrap());
        assert_eq!(state[5], number);
        // (what is drawn lies at the front: the second pass ran over it and no further)
        assert_eq!(state[1], drawn);
        assert!(taken[..drawn as usize].iter().all(|&t| t));
        back.Unmap(0, None);
        for list in &two {
            step.give_blocks(&list.held().blocks());
        }
        (drawn, refused)
    }
}

#[test]
fn a_step_that_finds_no_room_behind_the_last_begins_at_the_front() {
    let mut so_far = (0, 0);
    let first = take_turn(&mut so_far, 50_000, false);
    assert_eq!((first.place, first.fresh), (0, true));
    let next = take_turn(&mut so_far, 31_000, false);
    assert_eq!(next, Turn { place: 1, before: 0, fresh: false });
    assert_eq!(so_far, (2, 81_000));
    let full = take_turn(&mut so_far, 2_000, false);
    assert_eq!(full, Turn { place: 2, before: 1, fresh: true });
    assert_eq!(so_far, (3, 2_000));
    assert!(take_turn(&mut so_far, 10, true).fresh, "asked to wait for everything");
    // (a step is told to have no more groups than one can have)
    assert!(!take_turn(&mut so_far, u32::MAX, false).fresh);
    assert_eq!(so_far, (5, 10 + ROOM));
    for _ in 0..600 {
        let before = so_far.0;
        let turn = take_turn(&mut so_far, 100, false);
        assert_eq!((turn.place, turn.before), (before % TURNS, (before - 1) % TURNS));
        assert!(so_far.1 <= RING_ROOM - SPARE);
    }
}

#[test]
fn a_steps_groups_are_told_by_the_steps_before() {
    learn(63, 63_000);
    let was = groups_of(1_000);
    learn(1_000, 20_000);
    assert_eq!(groups_of(1_000), 22_000.max(was - was / 256));
    // Fewer by and by, never less than the last asked for.
    for _ in 0..3_000 {
        learn(100, 300);
    }
    assert!((3_300..3_600).contains(&groups_of(1_000)), "{}", groups_of(1_000));
}

#[test]
fn the_step_makes_the_titles_triangles() {
    let _turn = turn();
    let Some(device) = software() else {
        println!("no software adapter with enhanced barriers here: not run");
        return;
    };
    println!("the debug layer listens: {}", device.cast::<ID3D12InfoQueue>().is_ok());
    for (pack, ring) in [(false, false), (true, false), (false, true), (true, true)] {
        let step = Step::new(&device, pack, ring).unwrap_or_else(|e| panic!("the step: {e}: {:#?}", said(&device)));
        for (seed, calls, room) in [(1, 60, 8_192), (2, 300, 16_384), (3, 1_500, ROOM)] {
            let (drawn, refused) = step_matches(&device, &step, seed, calls, room);
            assert!(drawn > 4 * calls && refused == 0, "{drawn} groups drawn, {refused} calls refused");
            println!("{calls} calls, {drawn} groups the same, packed: {pack}, one behind another: {ring}");
        }
        // Without room for all: whole calls are left out, never a part of one.
        let (drawn, refused) = step_matches(&device, &step, 4, 300, 700);
        assert!(drawn <= 700 && refused > 0, "{drawn} groups drawn, {refused} calls refused");
    }
}

/// The groups asked for are counted in 32 bits, those of refused calls too: past them the count begins
/// at 0 again, and a call whose sum ran over must not be taken for one there is room for.
#[test]
fn groups_past_32_bits_are_refused() {
    let _turn = turn();
    let Some(device) = software() else {
        println!("no software adapter with enhanced barriers here: not run");
        return;
    };
    let step = Step::new(&device, false, false).unwrap_or_else(|e| panic!("the step: {e}: {:#?}", said(&device)));
    // SAFETY: plain creation.
    let heap: ID3D12DescriptorHeap = unsafe {
        device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: SLOTS,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })
    }
    .expect("a view heap");
    let shifts = upload(&device, &vec![0u32; SLOTS as usize]);
    let at = HeapAt { title: 1, heap: heap.clone(), start: start(&heap), shifts: address(&shifts), null_slot: NULL_SLOT };
    let block = step.take_block().expect("a block of jobs");
    let first = block * BLOCK;
    for job in first..first + BLOCK {
        step.write(job, [0; 3], 0, &Layout::NONE, Count::Direct(MOST));
    }
    // The first call has all the room there is. 65,537 calls of 65,535 groups count 2^32 - 1, and the
    // one behind them begins there.
    let spans = vec![Span { first, here: BLOCK, counts: 0 }; 65_538usize.div_ceil(BLOCK as usize)];
    let calls = spans.len() as u32 * BLOCK;
    // SAFETY: plain creation, recording and execution on the test's own device.
    unsafe {
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
            .unwrap();
        let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList7 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
        step.record(&list, &at, HEAP_VIEW, ROOM, &spans, false, &mut |w| crate::barriers::feed_wait(&list, w)).unwrap();
        list.Close().expect("the list closes");
        queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        queue.Signal(&fence, 1).unwrap();
        let event = CreateEventW(None, false, false, None).unwrap();
        fence.SetEventOnCompletion(1, event).unwrap();
        assert_eq!(WaitForSingleObject(event, 60_000).0, 0, "the step ran");
        let _ = CloseHandle(event);
        device.GetDeviceRemovedReason().expect("the device stands");
        let number = step.ring.steps.lock().unwrap().0;
        let state = *step.ring.data.add((number % RING) as usize);
        assert_eq!((state[0], state[1], state[4], state[6]), (calls.wrapping_mul(MOST), MOST, calls - 1, calls));
    }
    step.give_blocks(&[block]);
}
