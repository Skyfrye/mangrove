// The entries of `by_hash::LOCAL_WAVE_BODY`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
//
// Port of recompdev/tequila 7d92bfe (VODKA PR #1850 by motixo, 60fd1f4, not merged upstream),
// GPL-3.0: the three programs and their ranges are theirs.
&[
    // CS_GenerateShadowMasks_HairOnly, CS_GenerateShadowMasks, CS_GenerateShadowMasks_Raytraced
    // (8 x 8 threads, one console wave a tile; `WaveWide` in `whole.rs`, the last two only with
    // `LARP_WAVE_WIDE_RULES=1`). `[from, to)` is the shadow-sampling body: from the spill of two
    // scalars into lanes 0 and 1 of v73 (`v_writelane_b32 v73, s2/s3`, 0x1138 / 0x1108; the
    // Raytraced build has no spill and its body starts at 0x12a0) to the join before the
    // epilogue (0x7048 / 0x7018 / 0x6fb8). The cross-lane code in it:
    // - v73 lanes 0 and 1 are read back only at 0x6bc8 / 0x6b98 (`v_readlane_b32 s16/s17, v73,
    //   0/1`), inside the body: each host wave writes and reads its own lanes 0 and 1.
    // - `v_readfirstlane_b32 s95, v24` (0x1228 in HairOnly): an image load at scalar
    //   coordinates, the same in every lane.
    // - first-lane checks (`s_ff1` of EXEC, `v_readlane_b32` at that lane, compare, `s_bcnt1`,
    //   0x2eec-0x2f10 and 0x545c-0x5494 in HairOnly) that take a scalar path when every lane
    //   holds the same value: per host wave, the same per-lane values if both paths compute
    //   the same.
    // - "no lane needs it" skips (`s_bcnt1_i32_b64` of a compare ANDed with EXEC, then
    //   `s_cbranch_scc0`, 0x1ba4 and 0x1bd0 in HairOnly) around the multi-tap filters, and
    //   "every lane agrees" flags (`s_bcnt1`, `s_cselect_b32 .., 0, 1`, 0x27e4) that pick a
    //   filter. Per host wave these are the half-tile's (8 x 4): NOT the console's answer
    //   where one half agrees and the other does not, so a pixel there may take the other
    //   filter. Hence off by default, until pictures say it does not show.
    // The epilogue (the 64-lane bounding-box reductions at 0x7128-0x7364, the list loop at
    // 0x7368-0x75e0, the first-lane atomics and LDS at 0x7720-0x7ad8 in HairOnly) stays outside
    // and exchanges as before. Without the rule the body's masks are exchanged where not every
    // lane runs, so `widen` predicates the body's loops for the whole wave: a large program
    // with group barriers inside the shadow loops (65.9 ms against about 1.1 ms in hair
    // close-ups on an RTX 3080 Ti, as reported with the upstream PR).
    (0x0a5e_cfee_6b79_e13b, 0x1138, 0x7040), // CS_GenerateShadowMasks_HairOnly
    (0xbc76_c37f_9fa3_672b, 0x1108, 0x7010), // CS_GenerateShadowMasks
    (0x12b0_005a_30bc_18a9, 0x12a0, 0x6fb0), // CS_GenerateShadowMasks_Raytraced
]
