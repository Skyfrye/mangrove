//! More recording threads than the title's build has: eight, or what
//! `LARP_SUBRENDER_WORKERS` asks (6 to 8; 5 leaves the title as it is).
//!
//! The title records its parallel render phases on five threads, a count
//! compiled into it: its per-thread data are static arrays of five (by the
//! index byte in the thread's TLS block) or six (by index + flag, the
//! render thread first), addressed from some four thousand instructions,
//! and a setter called off those threads changes all six elements with
//! code written out six times. What is done about each, before the title
//! runs (the arrays first, the count last):
//!
//! 1. Every such array is moved to memory near the image with room behind
//!    it, and every instruction that addresses it is aimed there
//!    (`larp_loader::move_data`, which finds them itself and refuses on
//!    a count the build's table does not give). The first elements stay as
//!    they are laid out, so the title's code for its own five is unchanged.
//! 2. An added thread gets an index byte the build never used
//!    (`larp_game::subrender`, `added`), so its elements lie in that
//!    room, and the title's indexed code serves it as written.
//! 3. The setters that change "all six" are detoured to a thunk that runs
//!    each again for every added element (`larp_loader`, `replay`), from
//!    the first start of the recording threads on.
//! 4. What the title counts or encodes by thread: the count itself, the
//!    index byte a thread is given, the waiter's tag in a task's budget
//!    word (the thread's number, so it stays in four bits), the ranks that
//!    have a page reservation, and the mask of slots its contexts take in
//!    the textures' state records (a byte: eight threads at most). A record
//!    has two pointers for each of five such slots; an added thread's are
//!    kept here, by the record's address (`track_cell`).
//! 5. Arrays inside objects (the particle manager's, the async queue's
//!    events, the render-phase objects' viewports): the object is made
//!    longer and the added elements lie behind its end, or the array is
//!    used at its end. Where the title builds or rewrites an array element
//!    by element, with code written out for five, the added elements are
//!    done right after its last (`larp_loader::call_after`): the same
//!    call, or a copy of the last element where the title makes them alike.
//!
//! Async compute is turned off by the title's own switch (unless
//! `LARP_ASYNC_COMPUTE=1`, which keeps the title's five): each recording
//! thread would have a second context for it, and every context the title
//! makes keeps one of its twelve track slots for its life (the render
//! thread's graphics context and the five threads' two each are eleven; the
//! render thread has no async context). An open context takes a bit of a
//! 16-bit mask that starts at 0xFFF (`mov word [mask], 0xFFF`,
//! title+0x247116E); a context that finds it empty gets slot -1 and the
//! first state record it touches faults.
//!
//! With `LARP_SUBRENDER_ASYNC=1` it stays on. With the build's twelve
//! slots only as many threads get an async context as the slots leave room
//! for (11 - threads, three with eight), and that faults: the title uses a
//! recording thread's async context untested on paths of its own
//! (title+0x1258B6C asks for it with `mov ecx, 1`, title+0x6C65D4 reads it
//! directly), so a thread without one reads null + 0x12190 (title+0x4E6B097,
//! +0x4FE9CBF; walks aq7-aq9, 12-10). A thread without one is told async
//! compute is not allowed (`async_allowed`), which covers the phases only.
//!
//! `LARP_TRACK_SLOTS=20` (or 16, 18, 24) gives the title that many slots,
//! so that every recording thread keeps its async context (seventeen with
//! eight threads: 16 is one short): the mask is made a dword where more
//! than sixteen are asked (the instructions that take and give back a slot
//! rewritten at the same lengths, the high word set before the title
//! runs), the twelve static arrays by slot are moved with room for every
//! slot, a texture's state record gets entries for every slot (its size,
//! the fill and the clear value's offset rewritten) and the epochs of slots
//! 12 and on behind its clear value (six instructions called out to
//! routines of ours), and the async contexts' queue slots lie behind the
//! threads' graphics contexts' (three arrays by queue slot of sixteen).
//!
//! FIXED (12-17): the 12-10 faults had two causes. The twelfth array by
//! track slot, title+0x75E9580 (12 x 0x1E0, five lea sites), was not moved:
//! that is the 0x3F800012 read at title+0x5CD89C. And the async queue object
//! (title+0x75E7088, built at title+0x247A670) has rows for six async queue
//! slots only (5..10, 528 bytes each): queue slots past 10 wrote over the
//! heap behind it, the direct command-list pool among it (the garbage list
//! at title+0x2474CCE). With more async contexts the rows are allocated for
//! every queue slot and filled as the title fills its own, the queue-marker
//! test at title+0x4E8A3EF counts the added slots as per-frame ones, and a
//! graphics context's cross-queue cell and its async partner's first-use
//! cell stay one cell, as in the title (`track_cell`).
//!
//! `LARP_ASYNC_RECORDERS=6..8` with `LARP_ASYNC_COMPUTE=1` asks for that
//! many recording threads with async compute kept on (16 or 20 track
//! slots, so the title's 0x14A943959 is no longer cleared).
//!
//! After the arrays are moved, a step that fails leaves the title's count
//! at five: the moved arrays alone change nothing it does.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use larp_game::subrender::{Act, By, Fill, Subrender, Table};

/// The build's recording threads, and the elements it has by slot.
const BUILT: usize = 5;

struct Live {
    table: &'static Subrender,
    base: usize,
    /// Where each of the table's arrays is now.
    homes: Vec<usize>,
    /// The index bytes of the threads added.
    added: &'static [u8],
}

static LIVE: OnceLock<Live> = OnceLock::new();

/// The element of an added thread (its number among the added ones, its
/// index byte) in an array addressed by `by`.
fn element(by: By, k: usize, index: u8) -> usize {
    match by {
        By::Slot => index as usize + 1,
        By::Worker => index as usize,
        By::Thread | By::Rank => BUILT + k,
    }
}

/// The elements the build has in an array, and the elements it gets.
fn elements(by: By, highest: u8) -> (usize, usize) {
    match by {
        By::Slot => (BUILT + 1, highest as usize + 2),
        By::Worker => (BUILT, highest as usize + 1),
        By::Thread | By::Rank => (BUILT, 16),
    }
}

/// The bytes a moved array gets: every row where it is, and the last one
/// as long as the highest element needs.
fn room(t: &Table, highest: u8) -> usize {
    let (built, all) = elements(t.by, highest);
    t.len - built * t.stride + all * t.stride
}

impl Live {
    /// Calls `each` with the address of every added thread's element in
    /// every row of array `i`, and of the build's last element in that row.
    fn added_elements(&self, i: usize, mut each: impl FnMut(usize, usize)) {
        let t = &self.table.tables[i];
        let (built, _) = elements(t.by, 0);
        for &row in t.rows {
            let first = self.homes[i] + row;
            for (k, &index) in self.added.iter().enumerate() {
                each(first + element(t.by, k, index) * t.stride, first + (built - 1) * t.stride);
            }
        }
    }
}

/// The pointers a texture's state record would hold for the queue slots
/// behind the build's five (two for each: `first_use_rec`, `worker_xrec`),
/// by the record's address. A record's cells are never taken away: the
/// title clears a record it allocates, and so are they then.
static TRACK: std::sync::RwLock<Option<std::collections::HashMap<usize, &'static [std::sync::atomic::AtomicU64; CELLS]>>> = std::sync::RwLock::new(None);

/// Three cells for each recording thread (`track_cell`): its graphics
/// context's first use, the cross record its graphics context shares with
/// its async context, and the async context's own cross record.
const CELLS: usize = 24;

/// The recording threads, and whether their async contexts' queue slots lie
/// behind the graphics contexts' (`LARP_TRACK_SLOTS` with async compute):
/// `track_cell` then pairs each async context with its thread's graphics
/// context as the build's slot + 5 does.
static TRACK_THREADS: AtomicUsize = AtomicUsize::new(BUILT);
static TRACK_PAIRED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

const TRACK_TLS_SLOTS: usize = 512;
const SHADOW_TLS_SLOTS: usize = 64;

thread_local! {
    static TRACK_TLS: std::cell::RefCell<[(usize, *const [std::sync::atomic::AtomicU64; CELLS]); TRACK_TLS_SLOTS]> =
        const { std::cell::RefCell::new([(0, std::ptr::null()); TRACK_TLS_SLOTS]) };
    static SHADOW_TLS: std::cell::RefCell<[((usize, usize, usize), usize); SHADOW_TLS_SLOTS]> =
        const { std::cell::RefCell::new([((0, 0, 0), 0); SHADOW_TLS_SLOTS]) };
}

#[inline]
fn track_slot(entry: usize) -> usize {
    ((entry >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 55) & (TRACK_TLS_SLOTS - 1)
}

#[inline]
fn shadow_slot(key: (usize, usize, usize)) -> usize {
    let mixed = key
        .0
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ key.1.wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ key.2.wrapping_mul(0x94D0_49BB_1331_11EB);
    ((mixed >> 16) ^ mixed) & (SHADOW_TLS_SLOTS - 1)
}

/// Where record `entry` keeps pointer `kind` (0, 1) of queue slot `slot`
/// (five and on; the build's own below five are its own code's).
///
/// The build lays a record's two pointers out by queue slot q: `[q]` and
/// `[q + 5]`. Its graphics contexts have slots 0 to 4 and the async ones 5
/// to 9, one for each thread in the same order, so thread k's graphics
/// context's second pointer (`[k + 5]`) is its async context's first: the
/// two share it. With the async contexts' slots behind the graphics
/// contexts' (`TRACK_PAIRED`), a slot is taken back to its thread and role
/// so that they still share it: in the record itself for the build's five
/// threads, in a cell of ours for an added one. An async context's second
/// pointer (the build's `[q + 5]` past its ten) is a cell of ours.
extern "C" fn track_cell(entry: usize, slot: usize, kind: usize) -> *const std::sync::atomic::AtomicU64 {
    let threads = TRACK_THREADS.load(Ordering::Relaxed);
    let (k, role) = if TRACK_PAIRED.load(Ordering::Relaxed) && slot >= threads { (slot - threads, kind + 1) } else { (slot, kind) };
    if role == 1 && k < BUILT && TRACK_PAIRED.load(Ordering::Relaxed) {
        // The build's own cell `[k + 5]` of the record.
        return (entry + (k + BUILT) * 8) as *const std::sync::atomic::AtomicU64;
    }
    let at = (k * 3 + role).min(CELLS - 1);
    let idx = track_slot(entry);
    if let Some(cells) = TRACK_TLS.with_borrow(|cache| {
        let (cached_entry, ptr) = cache[idx];
        (cached_entry == entry && !ptr.is_null()).then_some(ptr)
    }) {
        // SAFETY: `TRACK` stores leaked `'static` arrays that are never removed or relocated.
        return unsafe { &(*cells)[at] };
    }
    let ptr: *const [std::sync::atomic::AtomicU64; CELLS] = {
        let guard = TRACK.read().unwrap_or_else(|e| e.into_inner());
        if let Some(cells) = guard.as_ref().and_then(|map| map.get(&entry)) {
            std::ptr::from_ref(*cells)
        } else {
            drop(guard);
            let mut map = TRACK.write().unwrap_or_else(|e| e.into_inner());
            let cells = *map.get_or_insert_with(Default::default).entry(entry).or_insert_with(|| Box::leak(Box::new([const { std::sync::atomic::AtomicU64::new(0) }; CELLS])));
            std::ptr::from_ref(cells)
        }
    };
    TRACK_TLS.with_borrow_mut(|cache| {
        cache[idx] = (entry, ptr);
    });
    // SAFETY: `ptr` points to a leaked `'static` array just retrieved from `TRACK`.
    unsafe { &(*ptr)[at] }
}

/// After the title cleared a record it just allocated (`entry`).
fn track_made(entry: usize, _: usize) {
    if let Some(cells) = TRACK.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|map| map.get(&entry)) {
        for cell in cells.iter() {
            cell.store(0, Ordering::Relaxed);
        }
    }
}

/// A view as the title keeps it (`rage_tex_view`): the texture at +8, the
/// range of its last transition at +0x12, its descriptor at +0x18.
#[repr(C, align(16))]
struct View([u8; 32]);

/// An added thread's views of the shadow maps' depth targets, by the row,
/// the thread and the target.
static SHADOW_VIEWS: std::sync::RwLock<Option<std::collections::HashMap<(usize, usize, usize), usize>>> = std::sync::RwLock::new(None);

/// The view of target `index` of the row at `row` for the thread whose
/// index byte is `scaled / 16`. The title's five views of a target differ
/// in nothing but the range each thread writes before it uses its own
/// (they have one descriptor), and a use begins and ends within one call
/// on one thread: an added thread's is a copy of the first thread's, taken
/// again at every use so that it follows the title's making the views anew.
extern "C" fn shadow_view(row: usize, scaled: usize, index: usize) -> usize {
    let key = (row, scaled >> 4, index);
    let tls_idx = shadow_slot(key);
    let view = SHADOW_TLS
        .with_borrow(|cache| {
            let (cached_key, ptr) = cache[tls_idx];
            (cached_key == key && ptr != 0).then_some(ptr)
        })
        .unwrap_or_else(|| {
            let known = SHADOW_VIEWS
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .and_then(|map| map.get(&key).copied());
            let ptr = known.unwrap_or_else(|| {
                let mut map = SHADOW_VIEWS.write().unwrap_or_else(|e| e.into_inner());
                *map.get_or_insert_with(Default::default)
                    .entry(key)
                    .or_insert_with(|| Box::leak(Box::new(View([0; 32]))) as *mut View as usize)
            });
            SHADOW_TLS.with_borrow_mut(|cache| {
                cache[tls_idx] = (key, ptr);
            });
            ptr
        });
    unsafe {
        let first = *((*(row as *const usize) + index * 8) as *const usize);
        std::ptr::copy_nonoverlapping(first as *const u8, view as *mut u8, 32);
    }
    view
}

unsafe extern "C" {
    fn larp_shadow_view_r12();
    fn larp_shadow_view_r15();
    fn larp_track_load_first();
    fn larp_track_store_first();
    fn larp_track_clear_second();
    fn larp_track_load_second();
    fn larp_track_store_second();
    fn larp_track_clear_first();
    fn larp_epoch_load_ebx();
    fn larp_epoch_store_esi();
    fn larp_epoch_load_r13d();
    fn larp_epoch_store_ebp();
    fn larp_epoch_store_edx_r10();
    fn larp_epoch_store_edx_r8();
}

// `LARP_TRACK_SLOTS`: a state record's epoch of track slot 12 and on,
// which its twelve at +0x50 have no room for, lies behind the clear value
// (+0x94 + count * TRACK_STRIDE, the count the word at +0x80): one routine
// for each of the six instructions (`WideTrack::epochs`), called in its
// place, the instruction itself below slot 12. They keep the flags and
// every other register.
std::arch::global_asm!(
    "
    .globl larp_epoch_load_ebx
larp_epoch_load_ebx:
    pushfq
    cmp ebp, 12
    jae 1f
    mov ebx, [r13 + rbp*4 + 0x50]
    popfq
    ret
1:  push rax
    movzx eax, word ptr [r13 + 0x80]
    imul eax, dword ptr [rip + {stride}]
    add rax, r13
    mov ebx, [rax + rbp*4 + 0x64]
    pop rax
    popfq
    ret

    .globl larp_epoch_store_esi
larp_epoch_store_esi:
    pushfq
    cmp ebp, 12
    jae 1f
    mov [r13 + rbp*4 + 0x50], esi
    popfq
    ret
1:  push rax
    movzx eax, word ptr [r13 + 0x80]
    imul eax, dword ptr [rip + {stride}]
    add rax, r13
    mov [rax + rbp*4 + 0x64], esi
    pop rax
    popfq
    ret

    .globl larp_epoch_load_r13d
larp_epoch_load_r13d:
    pushfq
    cmp r15d, 12
    jae 1f
    mov r13d, [r14 + r15*4 + 0x50]
    popfq
    ret
1:  push rax
    movzx eax, word ptr [r14 + 0x80]
    imul eax, dword ptr [rip + {stride}]
    add rax, r14
    mov r13d, [rax + r15*4 + 0x64]
    pop rax
    popfq
    ret

    .globl larp_epoch_store_ebp
larp_epoch_store_ebp:
    pushfq
    cmp r15d, 12
    jae 1f
    mov [r14 + r15*4 + 0x50], ebp
    popfq
    ret
1:  push rax
    movzx eax, word ptr [r14 + 0x80]
    imul eax, dword ptr [rip + {stride}]
    add rax, r14
    mov [rax + r15*4 + 0x64], ebp
    pop rax
    popfq
    ret

    .globl larp_epoch_store_edx_r10
larp_epoch_store_edx_r10:
    pushfq
    cmp eax, 12
    jae 1f
    mov [r10 + rax*4 + 0x50], edx
    popfq
    ret
1:  push r11
    movzx r11d, word ptr [r10 + 0x80]
    imul r11d, dword ptr [rip + {stride}]
    add r11, r10
    mov [r11 + rax*4 + 0x64], edx
    pop r11
    popfq
    ret

    .globl larp_epoch_store_edx_r8
larp_epoch_store_edx_r8:
    pushfq
    cmp eax, 12
    jae 1f
    mov [r8 + rax*4 + 0x50], edx
    popfq
    ret
1:  push r11
    movzx r11d, word ptr [r8 + 0x80]
    imul r11d, dword ptr [rip + {stride}]
    add r11, r8
    mov [r11 + rax*4 + 0x64], edx
    pop r11
    popfq
    ret
    ",
    stride = sym TRACK_STRIDE,
);

/// The bytes a state record has for each subresource: eight for each track
/// slot (96 in the build, more with `LARP_TRACK_SLOTS`).
static TRACK_STRIDE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(96);

// One routine for each of the six instructions (`track_slots`), called in
// its place: the instruction itself for a slot below five, else the same
// on the cell `track_cell` gives. `larp_track_cell` takes the record,
// the slot and the kind on the stack, returns the cell in rax and keeps
// every other register and the flags; the two that clear keep the flags
// themselves, the others stand before a `test` or a `cmp`.
std::arch::global_asm!(
    "
    .globl larp_track_cell
larp_track_cell:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {cell}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl larp_shadow_view
larp_shadow_view:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {view}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl larp_shadow_view_r12
larp_shadow_view_r12:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r12, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call larp_shadow_view
    lea rsp, [rsp + 24]
    mov r12, rax
    popfq
    ret

    .globl larp_shadow_view_r15
larp_shadow_view_r15:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r15, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call larp_shadow_view
    lea rsp, [rsp + 24]
    mov r15, rax
    popfq
    ret

    .globl larp_track_load_first
larp_track_load_first:
    cmp edi, 5
    jae 1f
    mov r12, [r13 + rdi*8]
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov r12, [rax]
    pop rax
    ret

    .globl larp_track_store_first
larp_track_store_first:
    cmp edi, 5
    jae 1f
    mov [r13 + rdi*8], r12
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov [rax], r12
    pop rax
    ret

    .globl larp_track_clear_second
larp_track_clear_second:
    pushfq
    cmp edi, 5
    jae 1f
    mov qword ptr [r13 + rdi*8 + 0x28], 0
    popfq
    ret
1:  push rax
    push r13
    push rdi
    push 1
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret

    .globl larp_track_load_second
larp_track_load_second:
    cmp r12d, 5
    jae 1f
    mov rbx, [r14 + r12*8 + 0x28]
    ret
1:  push rax
    push r14
    push r12
    push 1
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov rbx, [rax]
    pop rax
    ret

    .globl larp_track_store_second
larp_track_store_second:
    cmp r12d, 5
    jae 1f
    mov [r14 + r12*8 + 0x28], rbx
    ret
1:  push rax
    push r14
    push r12
    push 1
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov [rax], rbx
    pop rax
    ret

    .globl larp_track_clear_first
larp_track_clear_first:
    pushfq
    cmp r12d, 5
    jae 1f
    mov qword ptr [r14 + r12*8], 0
    popfq
    ret
1:  push rax
    push r14
    push r12
    push 0
    call larp_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret
    ",
    cell = sym track_cell,
    view = sym shadow_view,
);

/// `frame_run_render_phases` as it was.
static RUN_PHASES: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_run_render_phases(list)`, whose first call makes the
/// recording threads: before that call, the added threads' elements of the
/// arrays marked so become copies of the build's last one (which no thread
/// has had for its own yet), their wait semaphores are made, and the
/// setters start to run for them too.
extern "system" fn run_phases(list: usize, b: usize, c: usize, d: usize) -> u64 {
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| {
        let Some(live) = LIVE.get() else { return };
        let s = live.table;
        for (i, t) in s.tables.iter().enumerate() {
            if t.fill == Fill::Copy {
                // SAFETY: elements of an array of ours, `stride` long each;
                // no thread has an added element's index yet.
                live.added_elements(i, |element, last| unsafe {
                    std::ptr::copy_nonoverlapping(last as *const u8, element as *mut u8, t.stride);
                    for &at in t.fix {
                        let pointer = (element + at) as *mut usize;
                        if let Some(inside) = pointer.read().checked_sub(last).filter(|&inside| inside < t.stride) {
                            pointer.write(element + inside);
                        }
                    }
                });
            }
        }
        // SAFETY: the title's own maker of these semaphores, on its render
        // thread; the table of handles is ours, 16 long.
        let create: extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(live.base + s.semaphore_create) };
        live.added_elements(s.wait_semaphores, |element, _| unsafe { (element as *mut usize).write(create(0)) });
        larp_loader::replay_for(live.added);
    });
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(RUN_PHASES.load(Ordering::Acquire)) };
    larp_gpu::perfprobe::study_spin("spinrpb");
    larp_gpu::pathstamps::mark(larp_gpu::pathstamps::Point::Phases);
    let result = original(list, b, c, d);
    larp_gpu::pathstamps::mark(larp_gpu::pathstamps::Point::PhasesEnd);
    larp_gpu::perfprobe::study_spin("spinrp");
    result
}

/// The function of `reset` as it was.
static RESET: AtomicUsize = AtomicUsize::new(0);

/// In place of the function that sets every element of an array to -1: the
/// function, then the same for the added threads' elements.
extern "system" fn reset(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(RESET.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    if let Some(live) = LIVE.get() {
        let i = live.table.reset.1;
        let stride = live.table.tables[i].stride;
        // SAFETY: elements of an array of ours.
        live.added_elements(i, |element, _| unsafe { std::ptr::write_bytes(element as *mut u8, 0xFF, stride) });
    }
    result
}

/// After call `k` of `built`, whose rcx was `first`: the same for each
/// added thread's element, which lies as far behind the build's last as
/// its index says.
fn built(first: usize, k: usize) {
    let Some(live) = LIVE.get() else { return };
    let built = &live.table.built[k];
    let (count, _) = elements(built.by, 0);
    let rel = i32::from_le_bytes([built.call.bytes[1], built.call.bytes[2], built.call.bytes[3], built.call.bytes[4]]);
    let callee = (live.base + built.call.rva + 5).wrapping_add_signed(rel as isize);
    for &row in built.rows {
        let last = first.wrapping_add_signed(row);
        for (k, &index) in live.added.iter().enumerate() {
            let added = match built.into {
                Some(table) => live.homes[table] + element(built.by, k, index) * built.stride,
                None => last + (element(built.by, k, index) - (count - 1)) * built.stride,
            };
            // SAFETY: an element of an array of ours, or of an object the
            // title allocated as long as `grown` says; the function is the
            // one the title's call names, which takes the element only.
            unsafe {
                match built.act {
                    Act::Call => {
                        let call: extern "system" fn(usize) -> usize = std::mem::transmute(callee);
                        call(added);
                    }
                    Act::Copy => std::ptr::copy_nonoverlapping(last as *const u8, added as *mut u8, built.stride),
                }
            }
        }
    }
}

/// The functions that make and that refresh the slots' viewports, as they
/// were.
static VIEWPORTS_CREATE: AtomicUsize = AtomicUsize::new(0);
static VIEWPORTS_REFRESH: AtomicUsize = AtomicUsize::new(0);

/// The added threads' viewports of the table of seven: allocated if the
/// build's last is and they are not, and its bytes.
fn slot_viewports() {
    let Some(live) = LIVE.get() else { return };
    let v = &live.table.slot_viewports;
    let table = live.homes[v.table] as *mut usize;
    // SAFETY: the table of ours, as long as the highest index needs; the
    // title's allocator, on a thread of the title's.
    unsafe {
        let last = table.add(BUILT + 1).read();
        if last == 0 {
            return;
        }
        let allocate: extern "system" fn(usize) -> usize = std::mem::transmute(live.base + v.allocate);
        for &index in live.added {
            // A thread's slot, and the one after it.
            for entry in [index as usize + 1, index as usize + 2] {
                let mut viewport = table.add(entry).read();
                if viewport == 0 {
                    viewport = allocate(v.size);
                    if viewport == 0 {
                        continue;
                    }
                }
                std::ptr::copy_nonoverlapping(last as *const u8, viewport as *mut u8, v.size);
                table.add(entry).write(viewport);
            }
        }
    }
}

extern "system" fn viewports_create(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(VIEWPORTS_CREATE.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

extern "system" fn viewports_refresh(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(VIEWPORTS_REFRESH.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

/// The particle manager's three arrays at its end: (offset, bytes, fill).
fn particle_arrays(s: &Subrender) -> ([(usize, usize, u8); 3], usize) {
    let all = *s.added.iter().max().unwrap_or(&0) as usize + 1;
    let mut at = s.particles.size;
    let arrays = s.particles.arrays.map(|(_, stride, fill)| {
        let array = (at, all * stride, fill);
        at += (all * stride).next_multiple_of(8);
        array
    });
    (arrays, at.next_multiple_of(16))
}

/// The particle manager's constructor as it was.
static PARTICLES: AtomicUsize = AtomicUsize::new(0);

/// In place of the particle manager's constructor: the constructor, then
/// the arrays at the object's end filled as it fills the build's.
extern "system" fn particles(this: usize, b: usize, c: usize, d: usize) -> usize {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(PARTICLES.load(Ordering::Acquire)) };
    let result = original(this, b, c, d);
    if let Some(live) = LIVE.get() {
        for (at, bytes, fill) in particle_arrays(live.table).0 {
            // SAFETY: the object is allocated as long as these arrays need.
            unsafe { std::ptr::write_bytes((this + at) as *mut u8, fill, bytes) };
        }
    }
    result
}

/// The async queue's length with an event for every slot.
fn async_queue_size(s: &Subrender) -> usize {
    (s.async_queue.events_at + (*s.added.iter().max().unwrap_or(&0) as usize + 2) * 8).next_multiple_of(16)
}

/// In place of the call of the async queue's constructor: the call, then
/// an event for every slot behind the build's six.
extern "system" fn async_queue(this: usize, b: usize, c: usize, d: usize) -> usize {
    let Some(live) = LIVE.get() else { return 0 };
    let q = &live.table.async_queue;
    let rel = i32::from_le_bytes([q.construct.bytes[1], q.construct.bytes[2], q.construct.bytes[3], q.construct.bytes[4]]);
    let target = (live.base + q.construct.rva + 5).wrapping_add_signed(rel as isize);
    // SAFETY: the constructor the title's call names, and its own maker of
    // these events; the object is allocated as long as the events need.
    unsafe {
        let constructor: extern "system" fn(usize, usize, usize, usize) -> usize = std::mem::transmute(target);
        let result = constructor(this, b, c, d);
        let create: extern "system" fn() -> usize = std::mem::transmute(live.base + q.event_create);
        for slot in BUILT + 1..(async_queue_size(live.table) - q.events_at) / 8 {
            ((this + q.events_at + slot * 8) as *mut usize).write(create());
        }
        // Rows by async queue slot past the build's six (`WideTrack`):
        // filled as the constructor fills its own.
        let rows = ASYNC_ROWS.load(Ordering::Relaxed);
        if rows > 6 {
            let t = &live.table.wide_track;
            let block = ((this + 24) as *const usize).read();
            let fill = ((live.base + t.row_fill) as *const u64).read();
            for row in 6..rows {
                let at = (block + row * t.row_bytes) as *mut u64;
                for i in 0..64 {
                    at.add(i).write(fill);
                }
                at.add(64).write(u64::MAX);
                at.add(65).write(0);
            }
        }
        result
    }
}

/// The rows the async queue object has by async queue slot: the build's
/// six, or one for each thread (`WideTrack::async_rows`).
static ASYNC_ROWS: AtomicUsize = AtomicUsize::new(6);

/// `LARP_SUBRENDER_ASYNC=1`: the title's async compute stays on with
/// added threads, the build's five threads keeping their async contexts.
fn keep_async() -> bool {
    std::env::var("LARP_SUBRENDER_ASYNC").is_ok_and(|v| v.trim() == "1") || async_recorders().is_some()
}

/// `LARP_ASYNC_RECORDERS=6`, `7` or `8` with `LARP_ASYNC_COMPUTE=1`: that
/// many recording threads, each with its async compute context, in more
/// track slots than the build's twelve (`wide_slots`). Without it
/// `LARP_ASYNC_COMPUTE=1` keeps the title's five.
fn async_recorders() -> Option<usize> {
    if !std::env::var_os("LARP_ASYNC_COMPUTE").is_some_and(|v| v == "1") {
        return None;
    }
    let text = std::env::var("LARP_ASYNC_RECORDERS").ok()?;
    match text.trim().parse::<usize>() {
        Ok(n) if (BUILT + 1..=8).contains(&n) => Some(n),
        Ok(n) if n == BUILT => None,
        _ => {
            tracing::warn!("recording threads: LARP_ASYNC_RECORDERS={text} is not {BUILT} to 8; the title keeps its {BUILT}");
            None
        }
    }
}

/// The async contexts the recording threads' maker asked for so far, and
/// how many it gets.
static ASYNC_ASKED: AtomicUsize = AtomicUsize::new(0);
static ASYNC_CONTEXTS: AtomicUsize = AtomicUsize::new(BUILT);

/// The async contexts the threads get: what fits the track slots (twelve,
/// or `LARP_TRACK_SLOTS`) beside the render thread's graphics context and
/// the `threads` recording ones, or `LARP_SUBRENDER_ASYNC_CONTEXTS`. With
/// the build's twelve, five at most (the async mask's queue slots lie
/// behind the build's five threads' only when they are moved).
fn async_contexts(threads: usize) -> usize {
    let (slots, most) = match wide_slots() {
        Some(n) => (n, threads),
        None => (12, BUILT),
    };
    let fits = (slots - 1).saturating_sub(threads).min(most);
    match std::env::var("LARP_SUBRENDER_ASYNC_CONTEXTS").ok().and_then(|t| t.trim().parse::<usize>().ok()) {
        Some(n) => n.min(most),
        None => fits,
    }
}

/// `LARP_TRACK_SLOTS=16`, `18`, `20` or `24`: that many track slots instead
/// of the build's twelve (`WideTrack`), with added threads. Each context
/// keeps one for its life: the render thread's graphics context and each
/// recording thread's two, seventeen with eight threads (20 is the first
/// with room to spare). A state record grows by eight bytes per
/// subresource for each slot.
fn wide_slots() -> Option<usize> {
    let Ok(text) = std::env::var("LARP_TRACK_SLOTS") else {
        // `LARP_ASYNC_RECORDERS`: the render thread's context and two for
        // each thread; sixteen keep the build's word mask.
        return async_recorders().map(|n| if 1 + 2 * n <= 16 { 16 } else { 20 });
    };
    match text.trim().parse::<usize>() {
        Ok(n) if [16, 18, 20, 24].contains(&n) => Some(n),
        Ok(12) => None,
        _ => {
            tracing::warn!("recording threads: LARP_TRACK_SLOTS={text} is not 16, 18, 20 or 24; the build's twelve");
            None
        }
    }
}

/// The queue slots of ours: the recording threads' graphics contexts' and
/// their async ones' (the build has eleven).
const QUEUE_SLOTS: usize = 16;

/// Where the moved arrays of command allocators and lists by queue slot
/// are (`WideTrack::queue_lists`), 0 without `LARP_TRACK_SLOTS`.
static QUEUE_LISTS: AtomicUsize = AtomicUsize::new(0);
static QUEUE_LISTS_2: AtomicUsize = AtomicUsize::new(0);

/// In place of the call that makes a recording thread's async compute
/// context (the threads are made in order, once): the call for the
/// build's five, none for an added one.
extern "system" fn async_context(desc: usize, b: usize, c: usize, d: usize) -> usize {
    let Some(live) = LIVE.get() else { return 0 };
    let n = ASYNC_ASKED.fetch_add(1, Ordering::Relaxed);
    if n == 0 {
        // The device is made: the command allocators and lists of the
        // queue slots of ours are the title's last ones, as its 5 to 10 are
        // copies of 4.
        for at in [QUEUE_LISTS.load(Ordering::Relaxed), QUEUE_LISTS_2.load(Ordering::Relaxed)] {
            if at != 0 {
                // SAFETY: a moved array of ours with `QUEUE_SLOTS` qwords.
                unsafe {
                    let last = ((at + 10 * 8) as *const usize).read();
                    for slot in 11..QUEUE_SLOTS {
                        ((at + slot * 8) as *mut usize).write(last);
                    }
                }
            }
        }
    }
    if n >= ASYNC_CONTEXTS.load(Ordering::Relaxed) {
        return 0;
    }
    let site = &live.table.async_context;
    let rel = i32::from_le_bytes([site.bytes[1], site.bytes[2], site.bytes[3], site.bytes[4]]);
    let target = (live.base + site.rva + 5).wrapping_add_signed(rel as isize);
    // SAFETY: the function the title's call names, with its arguments.
    unsafe {
        let make: extern "system" fn(usize, usize, usize, usize) -> usize = std::mem::transmute(target);
        make(desc, b, c, d)
    }
}

/// The title's TLS index (`LARP_SUBRENDER_ASYNC`).
static TLS_INDEX: AtomicUsize = AtomicUsize::new(usize::MAX);
static ASYNC_ALLOWED: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_async_allowed(feature)`: its answer, except "no" on
/// a recording thread that has no async context.
extern "system" fn async_allowed(feature: usize, b: usize, c: usize, d: usize) -> usize {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(ASYNC_ALLOWED.load(Ordering::Acquire)) };
    let answer = original(feature, b, c, d);
    if answer & 0xFF == 0 {
        return answer;
    }
    let (Some(live), tls) = (LIVE.get(), TLS_INDEX.load(Ordering::Relaxed)) else { return answer };
    if tls == usize::MAX {
        return answer;
    }
    let s = live.table;
    // SAFETY: the thread's TLS array and the title's block in it (every
    // thread that runs title code has one); bytes and a pointer the title
    // keeps in that block.
    unsafe {
        let array: usize;
        std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags));
        let block = *(array as *const usize).add(tls);
        if block == 0 {
            return answer;
        }
        let flag = *((block + s.flag_at) as *const u8);
        let context = *((block + s.async_context_at) as *const usize);
        if flag != 0 && context == 0 {
            return 0;
        }
    }
    answer
}

/// `mov byte [rax + flag], 1` as the title has it, then the index byte:
/// the thread's number (sil) for the build's five, an added one's from
/// `added`, which are consecutive.
fn index_store_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.index_store.old.to_vec();
    stub.extend([0x40, 0x80, 0xFE, BUILT as u8, 0x72, 0x04]); // cmp sil, 5; jb +4
    stub.extend([0x40, 0x80, 0xC6, s.added[0] - BUILT as u8]); // add sil, first - 5
    stub.extend([0x40, 0x88, 0xB0]); // mov [rax + index], sil
    stub.extend((s.index_at as u32).to_le_bytes());
    stub.push(0xC3);
    stub
}

/// `movzx r10d, byte [rax + index]` as the title has it, then the
/// thread's number from an added thread's index byte.
fn tag_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.tag_index.old.to_vec();
    stub.extend([0x41, 0x80, 0xFA, s.added[0], 0x72, 0x04]); // cmp r10b, first; jb +4
    stub.extend([0x41, 0x83, 0xEA, s.added[0] - BUILT as u8]); // sub r10d, first - 5
    stub.push(0xC3);
    stub
}

/// The recording threads to run, if more than the build's: what
/// `LARP_SUBRENDER_WORKERS` asks for, else `most`.
fn asked(most: usize) -> Option<usize> {
    // `LARP_ASYNC_COMPUTE=1`: the title keeps its async compute, which needs
    // its five (an added thread's async context would take a track slot past
    // the title's twelve; tries of 12-10 with more slots faulted).
    if std::env::var_os("LARP_ASYNC_COMPUTE").is_some_and(|v| v == "1") {
        if let Some(n) = async_recorders() {
            tracing::info!("recording threads: {n}, each with its async compute context (LARP_ASYNC_COMPUTE=1 LARP_ASYNC_RECORDERS={n})");
            return Some(n);
        }
        tracing::info!("recording threads: the title keeps its {BUILT} and its async compute (LARP_ASYNC_COMPUTE=1)");
        return None;
    }
    let Ok(text) = std::env::var("LARP_SUBRENDER_WORKERS") else {
        return (most > BUILT).then_some(most);
    };
    match text.trim().parse::<usize>() {
        Ok(n) if n == BUILT => None,
        Ok(n) if (BUILT + 1..=most).contains(&n) => Some(n),
        _ => {
            tracing::warn!("recording threads: LARP_SUBRENDER_WORKERS={text} is not {BUILT} to {most}; the title keeps its {BUILT}");
            None
        }
    }
}

/// Gives the title in the image at `base` the recording threads
/// [`asked`] says, if it is a build we have the table
/// for. Call before any other hook is placed (a detour's moved
/// instructions would keep an address this aims elsewhere) and before the
/// title runs.
pub fn recording_threads(blake3_hex: &str, base: usize) {
    let Some(s) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.subrender) else {
        tracing::warn!("hook: none for this build (recording threads); the title keeps its {BUILT}");
        return;
    };
    // Eight at most: a recording thread's context takes a bit of a byte.
    let Some(threads) = asked((BUILT + s.added.len().min(larp_loader::MAX_ADDED)).min(8)) else { return };
    let added = &s.added[..threads - BUILT];
    let Some(tls) = larp_loader::title_tls_index() else {
        tracing::warn!("recording threads: the title's TLS index is not known; the title keeps its {BUILT}");
        return;
    };
    let highest = *s.added.iter().max().unwrap_or(&0);

    // 1. The arrays.
    let mut moved: Vec<larp_loader::Moved> = s
        .tables
        .iter()
        .map(|t| larp_loader::Moved { rva: t.rva as u32, len: t.len as u32, room: room(t, highest) as u32, sites: t.sites, extra: t.extra, fields: t.fields })
        .collect();
    // More track slots: the arrays by slot get the added elements (after
    // the tables, which `homes` names by their number).
    let wide = wide_slots();
    if let Some(n) = wide {
        moved.extend(s.wide_track.arrays.iter().map(|&(rva, len, sites)| larp_loader::Moved { rva, len, room: len / 12 * n as u32, sites, extra: &[], fields: &[] }));
        // The array by queue slot: sixteen, the title's eleven set by the
        // title at the device's making, the rest by us below.
        // The command allocators and lists by queue slot: sixteen, the
        // slots of ours copied from the title's last when the first async
        // context is made (`async_context`).
        for &(rva, len, sites) in &s.wide_track.queue_lists {
            moved.push(larp_loader::Moved { rva, len, room: QUEUE_SLOTS as u32 * 8, sites, extra: &[], fields: &[] });
        }
        let (rva, len, sites) = s.wide_track.queue_array;
        moved.push(larp_loader::Moved { rva, len, room: QUEUE_SLOTS as u32 * 8, sites, extra: &[], fields: &[] });
    }
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`; no title code has run and no hook is placed.
    let homes = match unsafe { larp_loader::move_data(base, &moved) } {
        Ok(homes) => homes,
        Err(e) => {
            tracing::warn!("recording threads: the title's arrays not moved: {e}; the title keeps its {BUILT}");
            return;
        }
    };
    let sites: u32 = s.tables.iter().map(|t| t.sites).sum();
    tracing::debug!("hook: recording threads: {} arrays moved, {sites} instructions aimed at them", s.tables.len());
    if wide.is_some() {
        let (_, len, _) = s.wide_track.queue_array;
        // As the title sets its own: the low dword -1, the high one 0.
        // SAFETY: the last range moved, `QUEUE_SLOTS` qwords of ours.
        for slot in len as usize / 8..QUEUE_SLOTS {
            unsafe { ((homes[homes.len() - 1] + slot * 8) as *mut u64).write(0xFFFF_FFFF) };
        }
    }
    if wide.is_some() {
        let n = homes.len();
        QUEUE_LISTS.store(homes[n - 3], Ordering::Relaxed);
        QUEUE_LISTS_2.store(homes[n - 2], Ordering::Relaxed);
    }
    let live = LIVE.get_or_init(|| Live { table: s, base, homes, added });
    for (i, t) in s.tables.iter().enumerate() {
        if t.fill == Fill::Ones {
            // SAFETY: elements of an array of ours.
            live.added_elements(i, |element, _| unsafe { std::ptr::write_bytes(element as *mut u8, 0xFF, t.stride) });
        }
    }

    let async_on = keep_async();
    if async_on && async_contexts(threads) < threads {
        tracing::warn!(
            "recording threads: LARP_SUBRENDER_ASYNC=1 with async contexts for {} of {threads} threads is known to fault (see subrender.rs; LARP_TRACK_SLOTS=20)",
            async_contexts(threads)
        );
    }
    match place(s, base, tls, threads, async_on, wide) {
        Ok(replayed) => tracing::info!(
            "recording threads: {threads} (index bytes {added:?} for the added ones), {replayed} setters reach each; {}",
            if async_on {
                format!(
                    "async compute on, async contexts for {} of them (LARP_SUBRENDER_ASYNC=1), {} track slots",
                    ASYNC_CONTEXTS.load(Ordering::Relaxed),
                    wide.unwrap_or(12)
                )
            } else {
                "async compute off".to_owned()
            }
        ),
        Err(e) => tracing::warn!("recording threads: {e}; the title keeps its {BUILT}"),
    }
}

/// Steps 3 to 5, the count last: with any of them missing the title keeps
/// its five threads.
fn place(s: &'static Subrender, base: usize, tls: u32, threads: usize, async_on: bool, wide: Option<usize>) -> Result<usize, String> {
    // SAFETY (every call below): the table is for this exact image (its
    // hash), mapped at `base`; each patch compares the bytes it replaces,
    // each detour decodes the function it is placed in, and no title code
    // runs yet.
    let patch = |what: &str, rva: usize, old: &[u8], new: &[u8]| unsafe {
        larp_loader::patch(base + rva, old, new).map_err(|e| format!("{what} at title+{rva:#x} not patched: {e}"))
    };
    let ends = |starts: &[usize]| -> Result<Vec<(usize, usize)>, String> {
        let rvas: Vec<u32> = starts.iter().map(|&f| f as u32).collect();
        unsafe { larp_loader::function_ends(base, &rvas) }
            .iter()
            .zip(starts)
            .map(|(end, &start)| end.map(|end| (base + start, base + end as usize)).ok_or(format!("title+{start:#x} is no function of the image")))
            .collect()
    };
    let detour = |what: &str, rva: usize, hook: usize, original: &AtomicUsize| -> Result<(), String> {
        let (start, end) = ends(&[rva])?[0];
        unsafe { larp_loader::detour_found(start, end, hook, original) }.map_err(|e| format!("{what} at title+{rva:#x} not placed: {e}"))
    };
    let with_last = |site: &larp_game::subrender::Site, last: &[u8]| -> Vec<u8> {
        let mut new = site.old.to_vec();
        let at = new.len() - last.len();
        new[at..].copy_from_slice(last);
        new
    };

    // 3. The setters.
    larp_loader::replay_bytes(tls, s.flag_at, s.index_at);
    let dirty = LIVE.get().map_or(0, |live| live.homes[s.dirty_words]);
    larp_loader::replay_dirty(std::array::from_fn(|row| dirty + s.tables[s.dirty_words].rows[row]));
    let starts: Vec<usize> = s.replay.iter().map(|&(start, _)| start).collect();
    let functions: Vec<(usize, usize, u32)> = ends(&starts)?.iter().zip(s.replay).map(|(&(start, end), &(_, dirty))| (start, end, dirty)).collect();
    let failed = unsafe { larp_loader::replay_install(&functions) };
    if let Some((at, e)) = failed.first() {
        return Err(format!("{} of {} setters not detoured, the first at {at:#x}: {e}", failed.len(), s.replay.len()));
    }

    // 5. Arrays inside objects, and elements the title constructs.
    let p = &s.particles;
    let (arrays, size) = particle_arrays(s);
    patch("the particle manager's size", p.alloc.rva, p.alloc.old, &with_last(&p.alloc, &(size as u32).to_le_bytes()))?;
    patch("the particle manager's size", p.free.rva, p.free.old, &with_last(&p.free, &(size as u32).to_le_bytes()))?;
    detour("the particle manager's constructor", p.constructor, particles as *const () as usize, &PARTICLES)?;
    for &(rva, array) in p.uses {
        patch("a particle array's offset", rva, &(p.arrays[array].0 as u32).to_le_bytes(), &(arrays[array].0 as u32).to_le_bytes())?;
    }
    let q = &s.async_queue;
    let size = (async_queue_size(s) as u32).to_le_bytes();
    patch("the async queue's size", q.alloc.rva, q.alloc.old, &with_last(&q.alloc, &size))?;
    patch("the async queue's size", q.free.rva, q.free.old, &with_last(&q.free, &size))?;
    unsafe { larp_loader::call_site(base + q.construct.rva, &q.construct.bytes, async_queue as *const () as usize) }
        .map_err(|e| format!("the async queue's constructor call not replaced: {e}"))?;
    for (k, b) in s.built.iter().enumerate() {
        unsafe { larp_loader::call_after(base + b.call.rva, &b.call.bytes, built, k) }
            .map_err(|e| format!("the call at title+{:#x} not replaced: {e}", b.call.rva))?;
    }
    for (site, size) in s.grown {
        patch("an object's size", site.rva, site.old, &with_last(site, &size.to_le_bytes()))?;
    }
    detour("the slot viewports' maker", s.slot_viewports.create, viewports_create as *const () as usize, &VIEWPORTS_CREATE)?;
    detour("the slot viewports' refresh", s.slot_viewports.refresh, viewports_refresh as *const () as usize, &VIEWPORTS_REFRESH)?;
    detour("the reset of an array", s.reset.0, reset as *const () as usize, &RESET)?;

    // 4. Counted or encoded by thread.
    unsafe { larp_loader::call_stub(base + s.tag_index.rva, s.tag_index.old, &tag_stub(s)) }
        .map_err(|e| format!("the waiter's tag at title+{:#x} not patched: {e}", s.tag_index.rva))?;
    unsafe { larp_loader::call_stub(base + s.index_store.rva, s.index_store.old, &index_store_stub(s)) }
        .map_err(|e| format!("the index byte's store at title+{:#x} not patched: {e}", s.index_store.rva))?;
    // Every rank the table of ours has an entry for; the title fills as
    // many as it has threads and the rest stay 0, which is what a rank
    // without an entry gets.
    for bound in &s.rank_bounds {
        patch("a rank bound", bound.rva, bound.old, &with_last(bound, &[(BUILT + s.added.len() - 1) as u8]))?;
    }
    let routines: [unsafe extern "C" fn(); 6] = [
        larp_track_load_first,
        larp_track_store_first,
        larp_track_clear_second,
        larp_track_load_second,
        larp_track_store_second,
        larp_track_clear_first,
    ];
    for (site, routine) in s.track_slots.iter().zip(routines) {
        // `jmp [rip]` and the routine's address: the title's call of the
        // stub goes on into the routine, which returns to the title.
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { larp_loader::call_stub(base + site.rva, site.old, &stub) }
            .map_err(|e| format!("a state record's slot at title+{:#x} not patched: {e}", site.rva))?;
    }
    let views: [unsafe extern "C" fn(); 2] = [larp_shadow_view_r12, larp_shadow_view_r15];
    for (site, routine) in s.shadow_views.iter().zip(views) {
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { larp_loader::call_stub(base + site.rva, site.old, &stub) }
            .map_err(|e| format!("a shadow map's view at title+{:#x} not patched: {e}", site.rva))?;
    }
    unsafe { larp_loader::call_after(base + s.track_made.rva, &s.track_made.bytes, track_made, 0) }
        .map_err(|e| format!("the state record's clearing at title+{:#x} not replaced: {e}", s.track_made.rva))?;
    patch("the contexts' slot mask", s.context_slots.rva, s.context_slots.old, &with_last(&s.context_slots, &[((1u32 << threads) - 1) as u8]))?;
    detour("frame_run_render_phases", s.run_phases, run_phases as *const () as usize, &RUN_PHASES)?;
    if async_on {
        // An added thread's async context is none: the title takes that
        // for no more async contexts left and would keep fewer threads.
        TLS_INDEX.store(tls as usize, Ordering::Relaxed);
        ASYNC_CONTEXTS.store(async_contexts(threads), Ordering::Relaxed);
        detour("frame_async_allowed", s.async_allowed, async_allowed as *const () as usize, &ASYNC_ALLOWED)?;
        let none = &s.async_context_none;
        patch("the recording threads' check of their async contexts", none.rva, none.old, &vec![0x90; none.old.len()])?;
        unsafe { larp_loader::call_site(base + s.async_context.rva, &s.async_context.bytes, async_context as *const () as usize) }
            .map_err(|e| format!("the async contexts' maker call not replaced: {e}"))?;
    } else {
        patch("async compute's switch", s.async_compute.rva, s.async_compute.old, &with_last(&s.async_compute, &[0]))?;
    }
    if let Some(n) = wide {
        let t = &s.wide_track;
        // Eight bytes per slot and subresource: `mul << shift`, with mul 1, 3,
        // 5 or 9 (a `lea reg, [reg + reg*scale]`, none for 1).
        let stride = n as u32 * 8;
        let shift = stride.trailing_zeros();
        let mul = stride >> shift;
        let scale: u8 = match mul {
            1 => 0,
            3 => 1,
            5 => 2,
            9 => 3,
            _ => return Err(format!("{n} track slots: {stride} bytes per subresource is no lea and shift")),
        };
        TRACK_STRIDE.store(stride, Ordering::Relaxed);
        // `LARP_TRACK_SLOTS_FROM=k` (a test): only slots k and on are free,
        // so that few contexts already take the added ones.
        let from = std::env::var("LARP_TRACK_SLOTS_FROM").ok().and_then(|t| t.trim().parse::<usize>().ok()).filter(|&k| k < n).unwrap_or(0);
        let free = ((1u64 << n) - 1) & !((1u64 << from) - 1);
        if n > 16 {
            // A dword mask: the high word set here (the title's start sets
            // the low one), and the instructions that take and give back a
            // slot made dword ones at the same lengths: `mov edx, [mask]`
            // (a plain REX for the 0x66), `lock cmpxchg [mask], r9d` and
            // `lock or [mask], eax` (a DS override, ignored, for the 0x66),
            // `cmp edx, eax`, `mov eax, r8d; nop`.
            // SAFETY: two bytes of the image's `.bss` behind the mask, which
            // no instruction addresses; no title code runs yet.
            unsafe { ((base + t.mask_at + 2) as *mut u16).write((free >> 16) as u16) };
            let prefixed = |site: &larp_game::subrender::Site, prefix: u8| -> Vec<u8> {
                let mut new = site.old.to_vec();
                new[0] = prefix;
                new
            };
            patch("the track slots' mask", t.mask_load.rva, t.mask_load.old, &prefixed(&t.mask_load, 0x40))?;
            patch("the track slots' mask", t.mask_swap.rva, t.mask_swap.old, &prefixed(&t.mask_swap, 0x3E))?;
            patch("the track slots' mask", t.mask_cmp.rva, t.mask_cmp.old, &prefixed(&t.mask_cmp, 0x40))?;
            patch("the track slots' mask", t.mask_bit.rva, t.mask_bit.old, &[0x44, 0x89, 0xC0, 0x90])?;
            patch("the track slots' mask", t.mask_release.rva, t.mask_release.old, &prefixed(&t.mask_release, 0x3E))?;
        }
        patch("the track slots' mask", t.mask.rva, t.mask.old, &with_last(&t.mask, &(free as u16).to_le_bytes()))?;
        if from > 0 {
            tracing::info!("recording threads: track slots {from} to {} free at the start (LARP_TRACK_SLOTS_FROM)", n - 1);
        }
        // A bit for each recording thread's async context.
        patch("the async contexts' mask", t.async_mask.rva, t.async_mask.old, &with_last(&t.async_mask, &[((1u32 << threads) - 1) as u8]))?;
        // Async contexts' queue slots from `threads` on, behind the graphics
        // contexts' (0 to threads - 1): 0xC - (7 - bit) becomes threads + bit.
        patch("the async contexts' queue slot", t.async_queue_slot.rva, t.async_queue_slot.old, &[0xB2, (threads + 7) as u8])?;
        patch("the async contexts' bit given back", t.async_release.rva, t.async_release.old, &[0x04, (threads as u8).wrapping_neg()])?;
        // The async queue object's rows: one for each thread's async
        // context, from the slot of the first (the threads' count).
        let rows = threads as u32 * t.row_bytes as u32;
        let mut alloc = t.async_rows.old[..1].to_vec();
        alloc.extend(rows.to_le_bytes());
        patch("the async queue's rows", t.async_rows.rva, t.async_rows.old, &alloc)?;
        patch("the async queue's first row", t.async_rows_first.rva, t.async_rows_first.old, &with_last(&t.async_rows_first, &[threads as u8]))?;
        let mut count = t.async_rows_count.old[..3].to_vec();
        count.extend((threads as u32).to_le_bytes());
        patch("the async queue's row count", t.async_rows_count.rva, t.async_rows_count.old, &count)?;
        ASYNC_ROWS.store(threads, Ordering::Relaxed);
        // Queue slots to fifteen take a marker index as they need one.
        patch("the contexts' marker index", t.marker_slots.rva, t.marker_slots.old, &[0x83, 0xF9, 0x0F])?;
        TRACK_THREADS.store(threads, Ordering::Relaxed);
        TRACK_PAIRED.store(true, Ordering::Relaxed);
        // rbx = count * stride + 0x94 + (n - 12) * 4 for every record:
        // `imul eax, edi, stride; lea rbx, [rax + size]`, the rest nops.
        let mut size = vec![0x69, 0xC7];
        size.extend(stride.to_le_bytes());
        size.extend([0x48, 0x8D, 0x98]);
        size.extend((0x94 + (n as u32 - 12) * 4).to_le_bytes());
        size.extend(nops(t.size.old.len() - size.len()));
        patch("the state record's size", t.size.rva, t.size.old, &size)?;
        // The entries' bytes: `lea rdx, [r8 + r8*mul]` (`mov edx, r8d; nop`
        // for 1), and its `shl edx, shift`.
        let fill: Vec<u8> = if mul == 1 { vec![0x44, 0x89, 0xC2, 0x90] } else { vec![0x4B, 0x8D, 0x14, scale << 6] };
        patch("the state record's fill", t.fill[0].rva, t.fill[0].old, &fill)?;
        patch("the state record's fill", t.fill[1].rva, t.fill[1].old, &[0xC1, 0xE2, shift as u8])?;
        for c in &t.clear {
            // The same `lea` with the scale (`shl` alone and a 4-byte nop
            // for 1), the same `shl` by the shift.
            let new: Vec<u8> = if mul == 1 {
                vec![0xC1, c.old[5], shift as u8, 0x0F, 0x1F, 0x40, 0x00]
            } else {
                vec![c.old[0], c.old[1], c.old[2], (c.old[3] & 0x3F) | scale << 6, c.old[4], c.old[5], shift as u8]
            };
            patch("the clear value's offset", c.rva, c.old, &new)?;
        }
        let epochs: [unsafe extern "C" fn(); 6] =
            [larp_epoch_load_ebx, larp_epoch_store_esi, larp_epoch_load_r13d, larp_epoch_store_ebp, larp_epoch_store_edx_r10, larp_epoch_store_edx_r8];
        for (site, routine) in t.epochs.iter().zip(epochs) {
            let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
            stub.extend((routine as usize as u64).to_le_bytes());
            unsafe { larp_loader::call_stub(base + site.rva, site.old, &stub) }
                .map_err(|e| format!("a state record's epoch at title+{:#x} not patched: {e}", site.rva))?;
        }
    }
    patch("the count", s.count.rva, s.count.old, &with_last(&s.count, &(threads as u32).to_le_bytes()))?;
    Ok(s.replay.len())
}

/// `len` bytes of no-ops, nine at most each.
fn nops(len: usize) -> Vec<u8> {
    const NOPS: [&[u8]; 9] = [
        &[0x90],
        &[0x66, 0x90],
        &[0x0F, 0x1F, 0x00],
        &[0x0F, 0x1F, 0x40, 0x00],
        &[0x0F, 0x1F, 0x44, 0x00, 0x00],
        &[0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00],
        &[0x0F, 0x1F, 0x80, 0x00, 0x00, 0x00, 0x00],
        &[0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
        &[0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
    ];
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        let k = (len - out.len()).min(9);
        out.extend_from_slice(NOPS[k - 1]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_cell_tls_cache_returns_same_pointer_and_observes_zeroing() {
        let dummy_entry = 0x1234_5670usize;
        let p1 = track_cell(dummy_entry, BUILT, 0);
        let p2 = track_cell(dummy_entry, BUILT, 0);
        assert_eq!(p1, p2);
        // SAFETY: `track_cell` returns a pointer to a leaked static `AtomicU64` slot.
        unsafe { (*p1).store(99, Ordering::Relaxed) };
        track_made(dummy_entry, 0);
        let p3 = track_cell(dummy_entry, BUILT, 0);
        // SAFETY: as above.
        assert_eq!(unsafe { (*p3).load(Ordering::Relaxed) }, 0);
    }
}
