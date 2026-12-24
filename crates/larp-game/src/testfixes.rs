//! The tester profile: every fix that waits for testers, switched on together.
//!
//! Each fix has its own switch (an environment variable, read once at the start, off when
//! unset). A tester build turns them all on by default; a public build leaves them off.
//!
//! TO ADD A FIX: add one row to [`FIXES`].
//! TO MAKE A TESTER BUILD: set [`TEST_FIXES_DEFAULT`] to `true`. A public build keeps `false`.
//!
//! What a tester can do (settings.ini, or F10 / the launcher's Settings page for the first):
//!
//! ```text
//! test_fixes = off                      ; everything off: behaves like the last public build
//! test_fixes_skip = LAMP_MEAN, FEED_PARALLEL    ; only these off
//! ```
//!
//! `LARP_TEST_FIXES=0|1` in the environment wins over the file. A variable of the table that
//! is already set (to anything, `0` too) is never changed. With the profile off nothing is set.

use std::sync::OnceLock;

/// The profile where neither settings.ini nor `LARP_TEST_FIXES` says: `true` in a tester
/// build, `false` in a public build.
pub const TEST_FIXES_DEFAULT: bool = true;

/// The variable that wins over settings.ini: `0` or `1`.
pub const ENV: &str = "LARP_TEST_FIXES";
/// settings.ini: `on`, `off` or `default`.
pub const KEY: &str = "test_fixes";
/// settings.ini: the fixes left off, by name, separated by commas.
pub const SKIP_KEY: &str = "test_fixes_skip";

/// What a fix is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Picture,
    Performance,
    Stability,
}

/// One fix: its switch, the value that turns it on, and what it does in one plain line.
#[derive(Debug, Clone, Copy)]
pub struct Fix {
    pub name: &'static str,
    pub on: &'static str,
    pub group: Group,
    pub about: &'static str,
}

const fn fix(name: &'static str, on: &'static str, group: Group, about: &'static str) -> Fix {
    Fix { name, on, group, about }
}

/// The table. One row a fix; the order is the order of the log line.
pub const FIXES: &[Fix] = &[
    // The fixes of tester build 50. Left out on purpose: study and recording tools, the player's
    // own choices (LARP_HEAT_HAZE), sub-options of a row (LARP_CHUNKS_*), the
    // two fault fixes that are on without the profile (LARP_READBACK_SNAPSHOT, LARP_DISPATCH_CLAMP),
    // and of each pair never tried together the one its report ranks lower
    // (LARP_MESH_DEPTH_TRIM).
    // Taken out after the first check runs (12-16), their switches still in the code, off unless set:
    // LARP_FEED_MEET (a count, not a fix: 8.8 ms a frame at the night street stop), LARP_SUN_LEAF_ALPHA
    // (tree canopies about 15 % brighter, tree shadows thin, about 0.5 ms), LARP_SHADER_EXACT_HEAVY (about
    // 0.2 ms at the street, 0.4 ms at the water stop; LARP_SHADER_FAST_FLAGS stays out too),
    // LARP_RECORD_POOL (about 0.2 ms, flagged by review), LARP_FMA_SPLIT (about 0.2 ms, no picture
    // difference at noon).
    // The row that says FLAGGED BY REVIEW: a check run can leave it off with `test_fixes_skip = ZERO_SYNC`.
    // The picture and stability round.
    fix("LARP_ALIAS_WRITES", "1", Group::Picture, "a view over a texture is copied again after the texture was written, so it cannot show the old picture"),
    fix("LARP_ALIAS_LAYOUTS", "1", Group::Stability, "copies that read a texture in a queue's own read layout are sent in a form the card accepts"),
    fix("LARP_ZERO_SPLIT", "1", Group::Picture, "a pooled texture in the middle of a two-part change is not cleared (specks on 8 and 12 GB cards)"),
    fix("LARP_COMPUTE_WRITTEN", "1", Group::Picture, "textures the compute queue writes count as written, so they are not cleared over (specks on 8 and 12 GB cards)"),
    fix("LARP_RT_PRIORITY", "1", Group::Stability, "ray-tracing buffers made outside our heaps are also kept in card memory first (full 8 GB cards)"),
    fix("LARP_ZERO_SYNC", "1", Group::Stability, "FLAGGED BY REVIEW (legality not proven, never run): our clears are waited for where the game states no wait"),
    fix("LARP_LAMP_MEAN", "1", Group::Picture, "lamp shadow filters store the mean of nine samples, not their sum"),
    fix("LARP_LAMP_TILE", "1", Group::Picture, "one lamp shadow filter keeps its side reads inside its own tile"),
    fix("LARP_DLSS_RR_GBUFFER_RENDER", "1", Group::Picture, "under DLSS Ray Reconstruction, in front of a mirror the guides read the picture's G-buffer, not the mirror's"),
    fix("LARP_CLASSIFIER_WAVE_WIDE", "0", Group::Picture, "lamp shadows at Ray-tracing quality high and ultra: no black squares at night (one shadow program is run in its earlier two-half form)"),
    fix("LARP_KEPT_AGAIN", "1", Group::Performance, "a texture read again soon after it was dropped is not dropped first next time (cards under 10 GB)"),
    fix("LARP_SPILL_TRIM", "1", Group::Performance, "over the memory budget, empty heaps are let go before texture detail drops"),
    fix("LARP_MIP_HANDLE_COUNT", "1", Group::Performance, "a texture detail change no longer makes every recording thread forget its buffers (streaming hitches)"),
    fix("LARP_MIP_BATCH", "1", Group::Performance, "texture detail changes of one frame are published together (streaming hitches)"),
    fix("LARP_CORE_FLOOR", "1", Group::Performance, "on a PC with few fast cores the game's threads may also use the slower cores"),
    fix("LARP_CHUNKS", "1", Group::Performance, "pipelines a place needed are remembered by map cell and made ahead on the next visit (fewer hitches)"),
    // The performance round.
    fix("LARP_FEED_PARALLEL", "1", Group::Performance, "game threads copy their graphics data side by side, not one at a time (street: about 9 ms measured)"),
    fix("LARP_FEED_SNAPSHOT", "1", Group::Performance, "with the one above: those copies read the heap's state with no lock"),
    fix("LARP_GC_WRITEBACK_FAST", "1", Group::Performance, "with the two above: the game's draw record copies go up together under a claim, with no stripe lock (street CPU 14.3 -> 12.7 ms, 720p street 16.4 -> 15.5 ms)"),
    fix("LARP_GC_WRITEBACK_NOFLUSH", "1", Group::Performance, "with the write-back claim: the title's cache flushes after its draw record copies are skipped (2.68 -> 2.23 processor ms a frame at the 720p street, frame 15.84 -> 15.24)"),
    fix("LARP_SUBMIT_NO_HELD", "1", Group::Performance, "submissions skip gathering the copies their lists hold, which only diagnostic counts read (0.2-0.8 processor ms a frame on the submit thread; night street 17.20 -> 16.93 ms on the second bench)"),
    fix("LARP_PHASE_ORDER_MOVES", "2", Group::Performance, "the two heaviest drawing jobs of a frame start first (street about -0.4 to -1.0 ms)"),
    fix("LARP_ALIAS_PACK", "1", Group::Performance, "cards under 10 GB: the shared pool of the title's render targets packed tighter, overlapping only where the title shares memory (Series S pool 462 -> 366 MB)"),
    fix("LARP_RT_SLABS_SPARSE", "1", Group::Performance, "prebuilt ray-tracing structures mapped where they lie instead of whole 4 MB slabs (with the next row: night street ray tracing 193 -> 164 MB)"),
    fix("LARP_RT_POSITIONS_CHUNK_KB", "64", Group::Performance, "the ray-tracing position copies' pool mapped in 64 KB chunks (less unused space)"),
    fix("LARP_PRESSURE_IDLE", "1", Group::Performance, "a card of more than 8 GB that stays over its memory budget first gives back the free space in its part-filled heaps, before a texture level goes (the 12 GB card crash, 12-16)"),
    fix("LARP_ASYNC_COMPUTE", "1", Group::Performance, "the title's own async compute (culls, volumetrics, particles, water, ray-tracing builds) runs on a compute queue beside the drawing (night street card 20.7 -> 20.0 ms, water 16.75 -> 16.2); costs processor time (5 recorders, not 8)"),
    fix("LARP_ASYNC_RECORDERS", "8", Group::Performance, "with async compute: 8 recording threads instead of the title's 5 (night street processor 17.4 -> 15.6 ms on the second bench, 12.7 -> 12.4 here; frame 0.1-0.3 ms faster)"),
    fix("LARP_ALIAS_POOL_EVICT", "1", Group::Stability, "after a change of the upscaler or its mode, the old frame's shared memory (0.5 to 0.9 GB) is given back; for cards under 10 GB, where the pool is shared"),
    fix("LARP_GI_LOWER", "1", Group::Performance, "global illumination turned back down from Ultra costs what the lower level costs, not Ultra's buffers until the game is restarted"),
    fix("LARP_LOG_OFF_THREAD", "1", Group::Performance, "the once-a-second report is written to the log by a thread of its own, so a slow disk or pipe does not hold a frame (RTX 5050 laptop, build 66, 12-22: one frame of 945 ms, 927 of it in that report; seven of our own runs show 100 to 4,073 ms)"),
    fix("LARP_STALL_LIGHT", "1", Group::Performance, "the report of a long frame reads every thread first and writes after, so none stays stopped while the log is written (owner PC, build 67, 12-23: reports of 0.25 to 2 s, three frames of 325 to 776 ms ended with theirs)"),
    fix("LARP_STALL_SPREAD", "1", Group::Performance, "the 16 reports of long frames are spread over the first 36 minutes instead of all in the first three, so a later hitch leaves one too"),
    fix("LARP_DRIVER_CACHE_OPEN", "1", Group::Performance, "NVIDIA's driver opens its shader cache file (up to 4 GB, read whole) while the game loads instead of at the first new pipeline in the world, where every other one waits for it (RTX 5050 laptop, build 66, 12-22: two frames of 2 s)"),
    fix("LARP_FILE_BUFFERED", "1", Group::Performance, "the game's archives are read through the Windows file cache instead of past it (the idea from 2archiver/Shiraz): faster loading, most on slow drives"),
    fix("LARP_UI_HALF", "1", Group::Performance, "cards under 10 GB with a 1080p output or smaller: the two 3840x2160 interface targets are made 1920x1080, about 50 MB less card memory, text edges a little harder (the idea from MorizBrasco/amer)"),
    fix("LARP_HEAP_FREE_BITMAP", "1", Group::Performance, "free space in the buffer heaps is found by a bitmap of pages (shorter stalls while streaming)"),
    fix("LARP_KEPT_FAST", "1", Group::Performance, "no lock when a slot already keeps the object it is given"),
    fix("LARP_BUFFER_INDEX_ATOMIC", "1", Group::Performance, "the buffer view index is updated without its lock"),
    fix("LARP_MIPS_READ_POOL", "1", Group::Performance, "mip read-backs take their buffers from a pool of sizes (VODKA; with the 13 rows below, owner PC 12-21 three pairs: street 21.25 -> 21.09 ms, water 18.78 -> 18.62, water 99% 19.81 -> 19.09, processor 2-25% lower)"),
    fix("LARP_HEAP_GROW_ONE", "1", Group::Performance, "a spare upload heap is made ahead on its own thread when the pool runs low (VODKA)"),
    fix("LARP_UPLOAD_HEAP_RETAIN", "1", Group::Performance, "empty upload heaps are kept as spares, fewer under memory pressure (VODKA)"),
    fix("LARP_UPLOAD_KEEP_LAST", "1", Group::Performance, "with less than 2 GB of the PC's memory free the last two spare upload heaps stay instead of being given back after 10 s and made again on the next streamed texture (owner PC, build 67, 12-23: six frames of 41 to 129 ms, seven of 41 to 57; the RTX 5050 laptop's log shows the same)"),
    fix("LARP_SAVE_LATE_DELETE", "1", Group::Performance, "a save's old version is deleted after the game has its answer (second PC 12-23: an autosave held a frame for 536 ms, over 90 ms of it in one deletion)"),
    fix("LARP_SAVE_REMEMBER", "1", Group::Performance, "the lists of saves and the room left come from memory while the save folders are unchanged (second PC 12-23: 8 to 31 ms each in every autosave, which a frame waits for)"),
    fix("LARP_CLOSE_HERE", "0", Group::Performance, "off in build 69: keeping it on with LARP_FILLED_PART doubled sudden long frames in 40 s drives on 16 threads (7-8 -> 16, 12-23 bisect); =1 reads a buffer on the thread that filled it"),
    fix("LARP_FILLED_PART", "0", Group::Performance, "off in build 69: keeping it on with LARP_CLOSE_HERE doubled sudden long frames in 40 s drives on 16 threads (7-8 -> 16, 12-23 bisect); =auto reads only the filled part on 12+ threads"),
    fix("LARP_EARLY_FLIP", "0", Group::Performance, "off in build 69: with late closing off it stalled next-frame jobs on the tail and raised sudden long frames in drives (7-8 -> 29) and standing 99% (+2.68 ms, 12-23 bisect); =auto starts the next frame early on 12+ threads"),
    fix("LARP_DEFER_LATE", "0", Group::Performance, "off in build 69: late closing concentrated piece waits on the submitting thread and caused 24-49 sudden long frames in 40 s drives vs 3-8 on build 68 (12-23); =auto enables late closes on 12+ threads"),
    fix("LARP_DEFER_START", "512", Group::Performance, "off in build 69 (build 68 default 512) beside late closing off: =auto hands calls over from the 32nd draw on only while late closes are active"),
    fix("LARP_TRUST_TITLE_TEXTURES", "1", Group::Performance, "a texture both card queues use waits only where the game waits (its own fences order it, as on the console); where the game has no wait, or the layer copies into the texture, the layer still waits (owner PC 12-23, own settings, with the row below: street 0.26 +- 0.06 ms shorter, water 0.09 +- 0.01; 8 threads 0.11 +- 0.02 and 0.13 +- 0.02); =0 waits always"),
    fix("LARP_TRUST_TITLE_UPLOADS", "1", Group::Performance, "new textures go up without a wait for card work of the other queue that does not name them (measured with the row above); =0 waits"),
    fix("LARP_TABLE_LOCKS", "1", Group::Performance, "each of the game's shared tables is written under a lock of its own, not one lock for all (owner PC 12-23, a third of the resolution, six pairs: water 0.22 +- 0.06 ms shorter, street 0.09 +- 0.11; second PC with 8 threads 0.07 +- 0.03 and 0.08 +- 0.03)"),
    fix("LARP_CLEAR_USED", "1", Group::Performance, "a list's draw state that is cleared looks only at what was used, not at every slot (a third of the resolution, by turns, 12-23: second PC with 8 threads street 0.50 +- 0.09 ms shorter, water 0.47 +- 0.07; owner PC 0.64 +- 0.24 and 0.25 +- 0.09); =0 looks at all"),
    fix("LARP_XMA_FAST", "1", Group::Performance, "the game's sound is decoded in about a tenth of the time (836,277 real frames decoded both ways 12-23: never more than one step of 65,536 apart); with the row above and the two below the second PC gained 0.76 +- 0.09 ms at the street and 0.60 +- 0.12 at the water, 5 rounds, every one faster"),
    fix("LARP_HEAP_HOLD_ONCE", "1", Group::Performance, "the heap pass holds its 6,000 copies with one hold (needs LARP_SUBMIT_NO_HELD, above): the pass 0.4 to 0.6 ms shorter"),
    fix("LARP_DSTORAGE_WAKE_FEW", "1", Group::Performance, "a storage request wakes as many streaming workers as it has reads for, not all of them"),
    fix("LARP_HEAP_PASS_POOL_FROM", "192", Group::Performance, "build 68 default (192) in build 69: raising to 1024 raised sudden long frames in 40 s drives (7-8 -> 13-18 on 16 threads, 98 -> 137 on 8 threads, 12-23 bisect); =1024 keeps ordinary heap passes on one thread"),
    fix("LARP_HEAP_PASS_STEAL", "0", Group::Performance, "off in build 69: stealing heap passes alongside POOL_FROM=1024 raised sudden long frames in 40 s drives (7-8 -> 18 on 16 threads, 98 -> 137 on 8 threads, 12-23 bisect); =1 lets waiters run an unstarted pass"),
    fix("LARP_TEXTURE_SETTLED", "1", Group::Performance, "streamed textures' views are looked at once a list; this and the twelve rows below, all together, 12-23, by turns: owner PC 0.17 +- 0.04 ms street and 0.18 +- 0.05 water, 5.7 and 3.3 ms less work of ours a frame; second PC, 8 threads, 0.43 +- 0.08 and 0.36 +- 0.10"),
    fix("LARP_COUNT_APART", "1", Group::Performance, "the report's counts of the recording threads are kept apart by thread"),
    fix("LARP_WORDS_TOGETHER", "1", Group::Performance, "the lists of draws' tables are written to scratch memory together"),
    fix("LARP_CONSTANTS_ONCE", "1", Group::Performance, "table constants outside the graphics heap are placed once a list (half of the 140,000 to 460,000 asked for a second are answered by it)"),
    fix("LARP_JOBS_TOGETHER", "1", Group::Performance, "mesh calls' index data jobs are written once, with their list's others (with LARP_MESHVS_INDEXED=2)"),
    fix("LARP_RECORDS_AHEAD", "1", Group::Performance, "pieces of deferred recording (12 threads or more) ask the records of tables into the cache some draws ahead"),
    fix("LARP_PIPELINES_AHEAD", "1", Group::Performance, "as above, what a bind reads of a pipeline"),
    fix("LARP_VIEWS_AHEAD", "1", Group::Performance, "as above, the views tables name"),
    fix("LARP_PIPELINE_ONCE", "1", Group::Performance, "a title pipeline's host pipeline is resolved once per set and frame"),
    fix("LARP_LOCK_SNAPSHOT", "1", Group::Performance, "flights' writes and pieces' copies are read from the thread's own copy, not under their lock"),
    fix("LARP_NAMES_SHARED", "1", Group::Performance, "a list's pipeline names are held, not copied"),
    fix("LARP_RECORD_ONCE", "1", Group::Performance, "a table entry's record is read once for its list"),
    fix("LARP_REUSE_ROOM", "1", Group::Performance, "lists of kept pieces and announced ranges are not made anew each time"),
    fix("LARP_HEAP_RELEASE_BG", "1", Group::Performance, "heaps are freed on a background thread (VODKA)"),
    fix("LARP_SHADOW_SLABS", "1", Group::Performance, "mirrored copies are placed in shared heaps instead of a resource each (VODKA)"),
    fix("LARP_COPY_SLABS", "1", Group::Performance, "small mirrored copies take pre-made pieces of standing heaps (tequila)"),
    fix("LARP_ONE_MAKER", "1", Group::Performance, "one thread makes a buffer's copy while the others wait for it (tequila)"),
    fix("LARP_OPT_COPY_BATCH", "1", Group::Performance, "the copies between two copy-queue signals go into one list (tequila)"),
    fix("LARP_OPT_LIST_REUSE", "1", Group::Performance, "spare lists are not cleared twice; one lock per batch (tequila)"),
    fix("LARP_OWNERLESS_VIEWS", "on", Group::Performance, "views without a resource are bounded instead of kept for the whole run (tequila)"),
    fix("LARP_FAST_HEAP_TABLES", "1", Group::Performance, "the view and sampler heap tables are cached per list (tequila)"),
    fix("LARP_COPY_MEMO", "1", Group::Performance, "repeat finds of a buffer's copy for views are remembered per list (tequila)"),
    fix("LARP_PARALLEL_HEAP_PASS", "1", Group::Performance, "large heap passes look at their slots on several threads (tequila)"),
    fix("LARP_BARRIERS_SORTED_RT", "1", Group::Performance, "ray-tracing build scratch ranges are kept sorted for the overlap check (tequila)"),
    fix("LARP_DEFER_PIECE", "512", Group::Performance, "deferred recording in pieces of 512 draws: fewer host lists (12-21 bp1: street p99 -1.6 ms, median -0.2 ms; 90 MB less of bind tables)"),
    fix("LARP_HEAP_PASS_HELPER", "1", Group::Performance, "the frame's heap pass runs on a thread of its own"),
    fix("LARP_DEPTH_SORT", "1", Group::Performance, "depth-only draws are recorded pipeline by pipeline (fewer pipeline changes)"),
    fix("LARP_PSO_DEDUP", "1", Group::Performance, "identical host pipelines and root signatures are shared"),
    fix("LARP_TABLE_LAZY_NOFG", "1", Group::Performance, "table lists are built only when needed, in runs where no frame generation can run"),
    fix("LARP_MESH_OWN_COUNTS", "1", Group::Performance, "mesh shaders tell the card their own output counts; kept instead of LARP_MESH_DEPTH_TRIM (never tried together)"),
    fix("LARP_MESHVS", "1", Group::Performance, "most mesh draws are sent to the card in vertex-shader form (less card work and power in the mesh draws)"),
    fix("LARP_SHADER_LANE_LOOP", "mesh2", Group::Performance, "with LARP_MESHVS: about 200 more mesh programs (plants, people, their shadows) can take the vertex-shader form, because a loop that only repeats the same work is translated as one pass; mesh2: the two programs of far trees too (on an RTX 5080 at 1712x960: water 0.15 +- 0.02 ms a frame less in 10 pairs, street 0.25 +- 0.09 in 4, same stills; run tree-own 12-23)"),
    fix("LARP_MESHVS_ONE_COMPANION", "1", Group::Performance, "with LARP_MESHVS: a pass of the vertex-shader form is not run again where it would repeat itself (same stills; night street: 0.18 ms less card time in the mesh draws by the per-draw timing, no frame time change on an RTX 5080)"),
    fix("LARP_KEPT_ROOM_MB", "256", Group::Performance, "card memory: kept textures are not dropped for the memory target while the texture heaps still have 256 MB free (texture churn on 8 and 12 GB cards)"),
    fix("LARP_SHADER_PLAIN_MUL", "3", Group::Performance, "the 1,000 heaviest shaders multiply plainly, without the console's rule that zero times anything is zero (not bit-exact; since build 54 also those that write a picture kept for later frames: 0.2 to 0.6 ms at the night street, 0.2 to 0.3 at the water and at noon on an RTX 5080, same stills; set it back to 1 if a black patch stays on screen)"),
    fix("LARP_SHADER_PLAIN_MINMAX", "1", Group::Performance, "minimum and maximum without the patch for the two zeros: their order is left to the card"),
    fix("LARP_SHADER_OPT", "49151", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_REMATERIALIZE", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_SCHED_LOADS", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_WAVE32_INTRINSICS", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_PIXEL_WAVE_SKIP", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_LOWER_IDIOMS", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_PROMOTE_BINDINGS", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_UNIFIED_ABI_PLANNER", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_PROMOTE_TABLE_UAVS", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_PROMOTE_SAMPLERS", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_WAVE_UNIFORM_OPT", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_PAIRED_SHADOWS", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_HEAP_NONUNIFORM", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_UNIFORM_FIRST_LANE", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_JOIN_EDGES", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_COHERENT_VIEWS", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_BVH_FENCES", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_F16_NATIVE", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_SHADER_F16_NARROW", "0", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_RQ_COMMITTED_GUARD", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_RAYBIN_MATCH", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_EXEC_CLEANUP", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_EXEC_EDGES", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_MATERIAL_READS", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_FORWARD_RAW_LANES", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_GFX_REG_OPT", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_LOCAL_INPUTS", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_INPUT_CASTS", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_LOCAL_LANE_READS", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_HALF_INDEX", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_NEXTGEN_CODEGEN", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_EXACT_VIEW_ID", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_EARLY_DEPTH_RECOVER", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_MESH_THREAD_BOUNDS", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_HOST_FLOAT", "1", Group::Performance, "one of 35 shader translator and binding optimizations ported from skuza-oss/vodka (GPL-3.0) and used together: street 0.5-0.9 ms, water 0.4-0.9 ms and night street 0.6 ms a frame less on the RTX 5080 (c65/c65t 12-21), 0.7-0.8 ms on a second PC (room15-17 12-20), stills the same day and night; shaders are translated again once"),
    fix("LARP_PIPELINE_USED_ONLY", "1", Group::Performance, "on a first start, only the pipelines the game draws are compiled before the world (the others when first drawn): the world opened after 60-90 s instead of 180-210 s with an empty cache, 2 frames over 100 ms in the walk against 4, a draw waiting for its pipeline 0.15 s on average against 1.1 s, stills the same (cold-used/cold-def 12-20); less room taken in NVIDIA's shader cache"),
    fix("LARP_PIPELINE_LIST_USED", "1", Group::Performance, "pipelines the game never draws are no longer kept waiting in the compile queue: 6,472 queued instead of 88,626 (a tester's laptop held 80,594 queued all session, none made), so the queue empties and its watchdog works again; frames, draw waits and stills the same (room47 12-22)"),
    fix("LARP_PIPELINE_SEED", "1221", Group::Performance, "the list of pipelines made on the loading screen now holds the 227 computes our runs dispatched since 12-08 (1,511 instead of 1,284): a GTX 1660 Ti tester's build 63 game froze 82 s in all, in 11 frames of 1-7.5 s, making 27 such computes when first dispatched, all of them on the new list; a first start with an empty cache takes some 5-15 s longer on the loading screen (pc2 12-21, stills the same)"),
    fix("LARP_COMPUTE_NEIGHBORS", "2", Group::Performance, "a compute not made yet when first dispatched takes its 2 neighbours on each side in the game's creation order to the front of the queue (the game dispatches a pass's computes together): the frozen frames above would have waited 42 s instead of 82 s had the list missed them"),
    fix("LARP_KEEP_DRAWN_TOP", "1500", Group::Performance, "on PCs with too little free memory to keep every made pipeline, the 1,500 most drawn are still kept from the loading screen on, up to 256 MB of blobs (a 16 GB tester kept 52 of 3,437 and waited 5-10 s for 617 pipelines on entering the world); changes nothing on PCs with room"),
    fix("LARP_THROTTLE_BLOB_ASKS", "1", Group::Performance, "pipeline workers held back for low memory still make pipelines a draw asked for when their blob is on disk (a 16 GB tester: 4 of 6 workers waited at world entry while about 1,000 such pipelines were asked for); changes nothing on PCs with room"),
    fix("LARP_REPLACE_BOUND", "1", Group::Performance, "four lighting computes (material masks, two GI final gathers, screen-probe history) run as ported from skuza-oss/vodka (GPL-3.0) with their resources bound directly instead of through the console's tables: street and water 0.4 ms a frame less on the RTX 5080 (bd1 12-21, two pairs: 21.06/21.34 vs 21.57/21.63 ms, 18.67/18.59 vs 19.04/19.01 ms), stills the same; it wins over the skip list below for these four"),
    fix("LARP_HIGH_GROUPS", "1", Group::Performance, "the history step of the ray-traced light's probes runs in groups twice as high (second PC 12-23, two runs each: 0.05 ms of the card's time a frame)"),
    fix("LARP_REPLACE_WATER_TRANS_TILED", "1", Group::Performance, "the light seen through water runs as ported from skuza-oss/vodka (GPL-3.0) in tiles (second PC 12-23, two runs each: 0.47 to 0.39 ms on the second card queue at the water)"),
    fix("LARP_REPLACE_BOUND_MORE", "1", Group::Performance, "three more computes (local-light gathers 8bbcbda6 and 776d835d, fog apply 57724872) run as our own translations rebound: constants and buffers bound directly instead of through the console's tables, same operations in the same order (WARP-checked against the translation): 0.15 ms of card time a frame (19-25% of each), street 0.12 ms and night street 0.4 ms less on the RTX 5080 (bm1 12-21), stills the same"),
    fix("LARP_REPLACE_BOUND4_CARD", "all", Group::Performance, "14 heavy compute programs (sun shadows, volumetrics, temporal resolves) rewritten by hand with direct bindings, each proven to give the same bits on the card: water 0.15-0.19 ms and street 0.1 ms a frame less on a second PC (room48 12-22, 3 pairs), stills the same day and night"),
    fix("LARP_FRAME_POOL_WAIT", "1", Group::Stability, "a start where the loading screen draws before the game has set up its frame memory waits for it instead of stopping (owner PC, build 67, 12-22, 9 s after the start; the idea from DismalWraps/Palmline)"),
    fix("LARP_COMMIT_YIELD", "1", Group::Stability, "a thread of the game that waits while another takes 64 KB more of its memory pool gives its processor away instead of spinning: with 8 waiting on 2 processors one take in five was held 4.7 to 5.5 s, never over 7 ms now; two pairs on a second PC no slower (cy16 12-22)"),
    fix("LARP_SHADER_REPLACE_SKIP", "940c2635dc1312f4,34fb51b8a0312e82,2dc364df5d3278b8", Group::Performance, "three hand-written lighting (GI) shaders are left out for their translations, which are faster with the plain multiply above (street and water 0.3 ms a frame less on the RTX 5080, stills the same day and night, h6/h7 12-20)"),
    fix("LARP_SOFT_RT_MISS", "1", Group::Stability, "on a card without hardware ray queries (GTX 10 and 16 series), the game's ray walks end at once instead of walking memory nothing built, which ran long enough for Windows to reset the card (GTX 1660 Ti, build 61: 5 device removals); street and water stills as with ray tracing off (srt2 12-21); changes nothing on RTX cards"),
    fix("LARP_PAD_KEEPS_DISPLAY", "1", Group::Stability, "playing with a controller keeps the display on: Windows turned it off after its timeout with no key pressed, and a display going off or on held the game up for 154 to 320 ms (four times in the runs since 12-19, so-day 12-22)"),
    fix("LARP_AUDIO_DECODER_PRIORITY", "15", Group::Stability, "the sound decoder runs ahead of the game's drawing threads (short sound gaps on processors with 4 to 8 threads; measured: no decoder block came late with it, not measured: that the gaps were heard, and Intel processors with two kinds of cores)"),
    fix("LARP_AUDIO_DRY", "1", Group::Stability, "counts the sound blocks the game had not mixed in time (each is heard as a 10 ms gap), one line a minute in play.log; changes nothing"),
    fix("LARP_AUDIO_MMCSS", "1", Group::Stability, "the thread that hands the sound to Windows runs in Windows' own class for sound, ahead of every other program (sound gaps on a busy PC)"),
    fix("LARP_AUDIO_RING", "8", Group::Stability, "the game keeps 8 steps of mixed sound (42.7 ms) ahead of Windows, not 4 (21.3 ms), so a mix that comes up to 20 ms late is no longer heard as a gap; the sound comes 21 ms later; =0 keeps the game's 4"),
    fix("LARP_REMOVAL_AGES", "1", Group::Stability, "when the graphics card is lost, the log says how long each unfinished piece of work had been on it (a hang of 2 s, or lost at once); changes nothing"),
    fix("LARP_BUFOBJ_PAGES", "1", Group::Performance, "the title's buffer objects send only the 4 KiB pages that changed, not the whole object at every close: about 20 MB less a frame over the PCIe link (rx -25% on the RTX 5080, stills clean, lb-pages1 12-18)"),
    fix("LARP_FEED_MIRROR", "1", Group::Performance, "PCs without Resizable BAR: the title writes its draw heap into a mapped copy and only the written parts go to the card, so the writing threads work in parallel again (street 27.0 -> 23.7 ms on the RTX 5080 without ReBAR, nothing with ReBAR; 174 MB more system memory there)"),
    fix("LARP_FEED_SCATTER", "1", Group::Performance, "PCs without Resizable BAR: the written parts of the draw heap reach the card in one card-side copy instead of ~20,000 small copies (street 23.7 -> 20.2 ms on the RTX 5080 without ReBAR, as fast as with it; never runs with ReBAR)"),
    fix("LARP_SUN_TILE_PACK", "1", Group::Picture, "sun shadow tiles packed right on NVIDIA: no 16x16 black squares on sunlit ground (port of recompdev/tequila, GPL-3.0); shaders translated again once"),
    fix("LARP_SHADER_ROUNDED_POINT", "1", Group::Picture, "sun shadows: the min/max pyramid reads the texel the console reads, so no 16x16 square of lit ground is drawn shadowed (port of larpcity/larp #4426; VODKA and tequila ship it on); one shader translated again once"),
    fix("LARP_FOG_TILE_BOUNDS", "1", Group::Picture, "night fog: the tile classifier's last group no longer takes list slots past the visible grid, so no fog tile is left out as a hard-edged block (port of skuza-oss/vodka fog_tile_bounds, GPL-3.0); one shader translated again once"),
    fix("LARP_CUBE_ARRAYS", "1", Group::Picture, "night lights: six point and capsule light programs read their far light profile as the cube array the title binds, so porch and street lamps seen from afar light the ground again (night street 12-20: a porch lit in both runs with it, dark in both without; port of skuza-oss/vodka 599d6c4, larp #1221, GPL-3.0); six shaders translated again once"),
    fix("LARP_FSR_FG_STILL_VECTORS", "1", Group::Picture, "FSR frame generation: where a colour stands still on the screen (a vehicle's shadow at speed) the generated frame gets no motion there, so the shadow is not torn into steps (driving at 7-13 m/s: shadow edge error 0.72x the motion with it, 1.19x without; 0.13-0.19 ms a frame, only with FSR frame generation)"),
    fix("LARP_PAGER_SLOT_REST", "1", Group::Stability, "streamed memory: 4 KiB slots given back while a storage read still writes them are not handed out again until it ends (port of skuza-oss/vodka c21b51c, GPL-3.0; drive A/B: no errors, same times and stills); one line a minute in play.log counts them"),
    fix("LARP_FED_LINES_BELOW", "1", Group::Picture, "shadows: the object boxes the sun shadow tile pass reads are never left out when the title puts them in the first 128 KiB of its graphics heap (night street 12-20: at least 8 left out in 105 s without it, none with it; same stills, no errors); 128 KiB more card memory"),
    fix("LARP_SPLIT_MORE", "1", Group::Picture, "dispatches over the card's 65,535-group limit run in parts, not cut short: the trail map (65,536 groups at any size), the fog light scattering and heat haze (over the limit above 1440p rendering: ultrawide, 4K) and the light atlas sprites (port of skuza-oss/vodka #4224 and PR 4626, GPL-3.0; night street and drive 12-20: no errors, stills clean, same times)"),
    fix("LARP_FG_MOTION_BLUR", "1", Group::Picture, "frame generation: the motion blur is as long as one shown picture (halved at 2x, a third at 3x), so what the camera follows at speed is not drawn out into double copies (port of skuza-oss/vodka PR 4580, GPL-3.0; all-1219 route with frame generation 2x 12-20: no errors, 20 stills clean)"),
    fix("LARP_HAIR_TILE_SHADOWS", "1", Group::Picture, "hair lit from behind by the sun no longer glows through its volume: it gets the sun's tiled hair shadows at the title's own local shadow setting (a three-instruction game patch, port of skuza-oss/vodka PR 4595, GPL-3.0-or-later; drive and all-1219 route 12-20: no errors, stills clean)"),
    fix("LARP_DLSS_TONE", "1", Group::Picture, "DLSS below native size (model M or L): the picture as bright as at native, no glowing railings or sparks (Performance was 4-9 % brighter; now within 2 %)"),
    fix("LARP_DLSS_TONE_CURVE", "log", Group::Picture, "DLSS model M or L: lamps and signs keep the glow around them, no sparks under them, fewer bright rims"),
    fix("LARP_SUN_ONE_SURFACE", "1", Group::Picture, "no grid of dark dots in the sun where a big object changes its level of detail (the girders of an overpass, 12-23): both versions are drawn into alternate pixels there, and one no longer shades the other"),
    fix("LARP_LOCAL_WAVE_BODY", "1", Group::Performance, "hair shadow masks in close-ups: their sampling stays inside each 32-lane wave on NVIDIA (0.30 -> 0.22 ms a frame on the RTX 5080; port of recompdev/tequila / VODKA PR #1850, GPL-3.0); one shader translated again once"),
    fix("LARP_LINK_BYTES", "1", Group::Stability, "counts what crosses the PCIe link by kind, one line every 10 s in play.log; changes nothing"),
    fix("LARP_HELPER_PRIORITY", "2", Group::Performance, "the heap pass helper thread runs at the highest normal priority (with the two below: 0.7 ms at the night street, 0.3 at the water, processor-bound at 1280x720 on an 8-thread PC)"),
    fix("LARP_DEFER_PRIORITY", "2", Group::Performance, "the deferred recording threads run at the highest normal priority, not above normal (with the rows around it)"),
    fix("LARP_DEFER_COMPUTE", "1", Group::Performance, "with async compute and deferred recording (12+ threads): the title's async compute lists are recorded in pieces by the deferred recording threads too, like its drawing lists (night street, RTX 5080, 16 threads: 11 ms less processor time a frame, pictures the same; at 12 threads no harm)"),
    fix("LARP_RELEASE_BG", "1", Group::Performance, "finished command lists and their held objects are let go on a background thread, not on the thread that submits (with the two above)"),
    fix("LARP_WHEELCHAIR_ON_FOOT", "1", Group::Stability, "in the wheelchair of chapter 1 (the hospital discharge) the left mouse button shoots and the right one aims, as on foot (they were the driving keys: shooting did nothing)"),
    fix("LARP_MAKEUP_MIRROR_FIX", "1", Group::Picture, "at the bathroom makeup mirror the face no longer turns dark, glossy and blotched (two shader translation fixes: colour outputs go to the enabled targets, and the makeup blur reads nothing past its weight table)"),
];

/// `on`/`off` as settings.ini and the variable give it: `1`, `on`, `true`, `yes` or `0`, `off`,
/// `false`, `no` (any case). `None` for anything else (`default`, a typing mistake).
pub fn parse_switch(text: &str) -> Option<bool> {
    let t = text.trim();
    let is = |words: &[&str]| words.iter().any(|w| t.eq_ignore_ascii_case(w));
    if is(&["1", "on", "true", "yes"]) {
        Some(true)
    } else if is(&["0", "off", "false", "no"]) {
        Some(false)
    } else {
        None
    }
}

/// Whether the profile is on: the variable, else the file, else [`TEST_FIXES_DEFAULT`]. A value
/// that is neither on nor off is passed over.
pub fn wanted(env: Option<&str>, ini: Option<&str>) -> bool {
    env.and_then(parse_switch).or_else(|| ini.and_then(parse_switch)).unwrap_or(TEST_FIXES_DEFAULT)
}

/// A name without its `LARP_` prefix, in capitals: how names are compared.
fn bare(name: &str) -> String {
    let n = name.trim().to_ascii_uppercase();
    n.strip_prefix("LARP_").map(str::to_owned).unwrap_or(n)
}

/// The names of a `test_fixes_skip` value: separated by commas (or spaces), empty ones left out.
pub fn skip_names(text: &str) -> Vec<&str> {
    text.split([',', ' ', '\t']).map(str::trim).filter(|n| !n.is_empty()).collect()
}

/// What the profile does at one start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub on: bool,
    /// The variables to set for the game, in table order.
    pub set: Vec<(String, String)>,
    /// Left off by `test_fixes_skip`.
    pub skipped: Vec<&'static str>,
    /// Already set, so left as they are.
    pub kept: Vec<&'static str>,
    /// Names in `test_fixes_skip` that are in no row.
    pub unknown: Vec<String>,
}

/// The plan over a table: off, nothing at all; on, every row that is neither already in
/// `existing` (by name, any case, whatever its value) nor skipped is set to its `on` value.
pub fn plan_of(table: &[Fix], profile: bool, skip: &[&str], existing: &[(String, String)]) -> Plan {
    if !profile {
        return Plan::default();
    }
    let mut plan = Plan { on: true, ..Plan::default() };
    for f in table {
        if existing.iter().any(|(k, _)| k.eq_ignore_ascii_case(f.name)) {
            plan.kept.push(f.name);
        } else if skip.iter().any(|s| bare(s) == bare(f.name)) {
            plan.skipped.push(f.name);
        } else {
            plan.set.push((f.name.to_owned(), f.on.to_owned()));
        }
    }
    plan.unknown = skip.iter().filter(|s| !table.iter().any(|f| bare(f.name) == bare(s))).map(|s| (*s).to_owned()).collect();
    plan
}

/// [`plan_of`] over [`FIXES`].
pub fn plan(profile: bool, skip: &[&str], existing: &[(String, String)]) -> Plan {
    plan_of(FIXES, profile, skip, existing)
}

/// The variables to add to the game's environment: none with the profile off.
pub fn apply(profile: bool, skip: &[&str], existing: &[(String, String)]) -> Vec<(String, String)> {
    plan(profile, skip, existing).set
}

impl Plan {
    /// The log's one line: `test fixes: off`, or
    /// `test fixes: on, N set, M skipped (names), K kept as set by the user (names)`.
    pub fn line(&self) -> String {
        if !self.on {
            return "test fixes: off".to_owned();
        }
        let names = |n: &[&str]| if n.is_empty() { "none".to_owned() } else { n.join(", ") };
        format!(
            "test fixes: on, {} set, {} skipped ({}), {} kept as set by the user ({})",
            self.set.len(),
            self.skipped.len(),
            names(&self.skipped),
            self.kept.len(),
            names(&self.kept)
        )
    }

    /// A second line for names in `test_fixes_skip` that are in no row; `None` with none.
    pub fn unknown_line(&self) -> Option<String> {
        (!self.unknown.is_empty()).then(|| format!("test fixes: unknown names in {SKIP_KEY}, ignored: {}", self.unknown.join(", ")))
    }
}

/// A settings file's bytes as text: UTF-16 by its byte order mark, else UTF-8.
fn decode(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], le: bool| {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xff, 0xfe, rest @ ..] => utf16(rest, true),
        [0xfe, 0xff, rest @ ..] => utf16(rest, false),
        _ => String::from_utf8_lossy(bytes).trim_start_matches('\u{feff}').to_owned(),
    }
}

/// The last value of `key` (any case) in a settings file's text; a value ends at a `;` or `#`.
fn ini_value(text: &str, key: &str) -> Option<String> {
    text.lines().rev().find_map(|line| {
        let t = line.trim();
        if t.starts_with([';', '#', '[']) {
            return None;
        }
        let (k, v) = t.split_once('=')?;
        k.trim().eq_ignore_ascii_case(key).then(|| v.split([';', '#']).next().unwrap_or("").trim().to_owned())
    })
}

/// The plan for this start, from settings.ini's bytes (`None`: no file), the value of
/// `LARP_TEST_FIXES` and the environment the process was started with.
pub fn plan_at_start(settings_ini: Option<&[u8]>, env: Option<&str>, existing: &[(String, String)]) -> Plan {
    let text = settings_ini.map(decode).unwrap_or_default();
    let skip = ini_value(&text, SKIP_KEY).unwrap_or_default();
    plan(wanted(env, ini_value(&text, KEY).as_deref()), &skip_names(&skip), existing)
}

static AT_START: OnceLock<Plan> = OnceLock::new();

/// Keeps this start's plan for the log and the menu (F10). Once.
pub fn remember(plan: Plan) {
    let _ = AT_START.set(plan);
}

/// This start's plan; `None` in a process that made none (the launcher).
pub fn at_start() -> Option<&'static Plan> {
    AT_START.get()
}

/// How the profile stands in this run, for the menu (F10): the log's line.
pub fn status() -> String {
    match at_start() {
        Some(p) => format!("This run: {}.", p.line().trim_start_matches("test fixes: ")),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    #[test]
    fn the_table_has_no_duplicate_name_and_no_empty_cell() {
        for (i, f) in FIXES.iter().enumerate() {
            assert!(f.name.starts_with("LARP_") && f.name.len() > 5, "row {i}: `{}` is not a LARP_ name", f.name);
            assert_eq!(f.name, f.name.trim().to_ascii_uppercase(), "row {i}: the name is in capitals, without spaces");
            assert!(!f.on.trim().is_empty(), "{}: no value that turns it on", f.name);
            assert!(!f.about.trim().is_empty(), "{}: no description", f.name);
            assert!(!f.about.contains('\n'), "{}: the description is one line", f.name);
            assert!(!FIXES[..i].iter().any(|g| g.name.eq_ignore_ascii_case(f.name)), "{} is in the table twice", f.name);
            assert_ne!(f.name, ENV, "the profile's own switch is not a fix");
        }
    }

    #[test]
    fn the_rows_taken_out_after_the_first_check_runs_stay_out() {
        assert_eq!(FIXES.len(), 175);
        for gone in ["LARP_FEED_MEET", "LARP_SUN_LEAF_ALPHA", "LARP_SHADER_EXACT_HEAVY", "LARP_RECORD_POOL", "LARP_FMA_SPLIT", "LARP_JOB_PRIORITY"] {
            assert!(!FIXES.iter().any(|f| f.name == gone), "{gone} is back in the table");
            assert!(!plan(true, &[], &[]).set.iter().any(|(k, _)| k == gone), "{gone} is set by the profile");
        }
    }

    #[test]
    fn off_sets_nothing_at_all() {
        // Whatever the skip list and the environment hold: nothing is added, so the game's
        // environment is what it was.
        for existing in [env(&[]), env(&[("LARP_ALIAS_WRITES", "1"), ("PATH", "x")])] {
            for skip in [&[][..], &["LAMP_MEAN", "nonsense"][..]] {
                assert!(apply(false, skip, &existing).is_empty());
                let p = plan(false, skip, &existing);
                assert_eq!(p, Plan::default());
                assert_eq!(p.line(), "test fixes: off");
                assert_eq!(p.unknown_line(), None);
            }
        }
    }

    #[test]
    fn on_sets_every_row_that_is_not_set_and_not_skipped() {
        let all: Vec<(String, String)> = FIXES.iter().map(|f| (f.name.to_owned(), f.on.to_owned())).collect();
        assert_eq!(apply(true, &[], &env(&[("PATH", "x")])), all);
        assert_eq!(plan(true, &[], &[]).line(), format!("test fixes: on, {} set, 0 skipped (none), 0 kept as set by the user (none)", FIXES.len()));
    }

    const T: &[Fix] = &[
        fix("LARP_A", "1", Group::Picture, "a"),
        fix("LARP_B", "2", Group::Performance, "b"),
        fix("LARP_C", "on", Group::Stability, "c"),
        fix("LARP_D", "1", Group::Stability, "d"),
    ];

    #[test]
    fn what_the_user_set_always_wins() {
        // Set to 0, to the on value, to nothing, in another case: never changed, never set again.
        let existing = env(&[("LARP_A", "0"), ("larp_b", ""), ("LARP_C", "on")]);
        let p = plan_of(T, true, &[], &existing);
        assert_eq!(p.set, env(&[("LARP_D", "1")]));
        assert_eq!(p.kept, ["LARP_A", "LARP_B", "LARP_C"]);
        assert_eq!(p.line(), "test fixes: on, 1 set, 0 skipped (none), 3 kept as set by the user (LARP_A, LARP_B, LARP_C)");
        // A skipped name the user also set is the user's: kept, not skipped.
        let p = plan_of(T, true, &["A"], &existing);
        assert_eq!((p.kept.len(), p.skipped.len()), (3, 0));
    }

    #[test]
    fn skipped_names_take_a_prefix_or_none_in_any_case() {
        let p = plan_of(T, true, &["larp_a", "C", " Larp_D "], &[]);
        assert_eq!(p.set, env(&[("LARP_B", "2")]));
        assert_eq!(p.skipped, ["LARP_A", "LARP_C", "LARP_D"]);
        assert!(p.unknown.is_empty());
        assert_eq!(p.line(), "test fixes: on, 1 set, 3 skipped (LARP_A, LARP_C, LARP_D), 0 kept as set by the user (none)");
    }

    #[test]
    fn an_unknown_skipped_name_is_said_and_changes_nothing() {
        let p = plan_of(T, true, &["B", "LARP_NOPE", "typo"], &[]);
        assert_eq!(p.set.len(), 3);
        assert_eq!(p.skipped, ["LARP_B"]);
        assert_eq!(p.unknown_line().as_deref(), Some("test fixes: unknown names in test_fixes_skip, ignored: LARP_NOPE, typo"));
    }

    #[test]
    fn the_variable_wins_over_the_file_and_the_file_over_the_default() {
        assert!(wanted(Some("1"), Some("off")));
        assert!(!wanted(Some("0"), Some("on")));
        assert!(wanted(None, Some("ON")));
        assert!(!wanted(None, Some("off")));
        // `default`, nothing, or a mistake: the build's default.
        for (e, i) in [(None, None), (None, Some("default")), (Some("maybe"), Some("")), (Some(""), None)] {
            assert_eq!(wanted(e, i), TEST_FIXES_DEFAULT);
        }
        // A mistake in the variable leaves the file's word.
        assert!(wanted(Some("maybe"), Some("on")));
    }

    #[test]
    fn the_file_is_read_as_a_tester_writes_it() {
        let ini = b"[picture]\r\nframe_rate = 60\r\n; test_fixes = off\r\nTest_Fixes = on ; all of them\r\ntest_fixes_skip = LAMP_MEAN, larp_feed_parallel, WRONG\r\n";
        let p = plan_at_start(Some(ini), None, &[]);
        assert!(p.on);
        let skipped = ["LARP_LAMP_MEAN", "LARP_FEED_PARALLEL"];
        let rest: Vec<(String, String)> =
            FIXES.iter().filter(|f| !skipped.contains(&f.name)).map(|f| (f.name.to_owned(), f.on.to_owned())).collect();
        assert_eq!(p.set, rest);
        assert_eq!(p.skipped, skipped);
        assert_eq!(p.unknown, ["WRONG"]);
        // The variable at 0 wins over the file's `on`: nothing is set.
        assert_eq!(plan_at_start(Some(ini), Some("0"), &[]), Plan::default());
        // No file, no variable: the build's default; the variable alone turns it on.
        assert_eq!(plan_at_start(None, None, &[]).on, TEST_FIXES_DEFAULT);
        assert_eq!(plan_at_start(None, Some("1"), &[]).set.len(), FIXES.len());
        // UTF-16 with a byte order mark, as Notepad may save it.
        let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain("test_fixes = on\r\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert!(plan_at_start(Some(&utf16), None, &[]).on);
    }
}
