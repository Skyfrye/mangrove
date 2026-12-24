// The entries of `by_hash::PROFILES` (`LARP_SHADER_PROFILES`): per-program optimization
// profiles (`OptProfile`), keyed by the program's hash. This file is not in
// `crate::sources()`: each program's cache key takes the profile that applies to it
// (`crate::emit::rules_for`).
//
// Port of skuza-oss/vodka v0.8.1 (da4549a) `emit/by_hash/profiles.rs`, GPL-3.0 (vodka:
// adapted from @frizzynero, nerofrizzy/Whiskey v0.1.1). Only the entries whose profile
// this tree has the passes for; left out, as this tree has no block-local reuse scopes, no
// capped loop hoisting and no sinking or rematerialization phases:
//   BalancedRemat            0x5cf00dc39042edaf 0x1cd9bc634417a981
//   BalancedSinkRemat        0xbe6ce5d849d51127 0x20b78ee12ecdb57d 0x78a7a69c077ecfdc
//                            0xb36c288fccc767b0
//   BalancedRematWide        0xdf11dcd012cd7382 0x48e74d16cbfa45e3 0xa944b2f732760372
//   Aggressive               0x398971d1222d8f95
//   AggressiveRemat          0x6bb493a39685ddcc
//   AggressiveSinkRemat      0xf133e35efed2a48a 0x0a5ecfee6b79e13b 0x818a9a0ec6a53abb
//                            0x093c64546c55554e
//   AggressiveSinkRematWide  0x9c15f00bc28065f6 0xd6dba265fd10bc2b
//   RematOnly                0x3711fdad456538a1 0xea2eadde55090b27
&[
    // --- Compute programs ---
    (0x922e1d0ee1e19a85, OptProfile::NoHoist),
    (0x919bafe017d59512, OptProfile::NoHoistWide),
    (0xa3d1a26ad0c8c2cd, OptProfile::NoFixed),
    (0x1c8165626a581de4, OptProfile::NoHoist),
    (0xcf7a9d328289d2a8, OptProfile::LoopOnlyDescWide),
    (0x348e1e8c414c7eca, OptProfile::NoFixed),
    (0x9938c251a313fe28, OptProfile::LoopOnlyDescWide),
    (0xab5455fc6abb804f, OptProfile::NoFixed),
    (0x5a51983c7d66607b, OptProfile::WideLoads),
    (0x7a071f906f98311b, OptProfile::WideLoads),
    (0x407e2119439e40e1, OptProfile::WideLoads),
    (0x9be0368502fe75a0, OptProfile::WideLoads),
    (0xb6df66af105d8b2d, OptProfile::LoopOnlyDescWide),
    (0xbba90b2f0ff2eada, OptProfile::LoopOnlyDescWide),
    (0x5b6eed17c131f881, OptProfile::NoHoistWide),
    (0x231d2daa66789312, OptProfile::LoopOnlyDescWide),
    (0xd9978c76c746d809, OptProfile::WideLoads),
    (0x9a6eb0b35e956927, OptProfile::LoopOnlyDescWide),
    // --- Pixel and paired mesh programs ---
    (0xe5a6ec7657990b89, OptProfile::NoHoistWide),
    (0x21e71a8255a23fba, OptProfile::NoHoist),
    (0x94d281151ca58b4f, OptProfile::LoopOnlyDescWide),
    (0xef5409053e14aa82, OptProfile::LoopOnlyDescWide),
    (0x6695d7f5e3f6d351, OptProfile::WideLoads),
    (0x3488a0567a9d10df, OptProfile::WideLoads),
    (0x8fc72d8fa74c12f0, OptProfile::WideLoads),
    (0xa0f0a3c97bd2074d, OptProfile::NoHoistWide),
    (0x4ee6e34d8e008c63, OptProfile::NoHoistWide),
    // --- Standard pins (vodka: kept from its pressure heuristic; nothing changes here) ---
    (0xbad01f53f53248e5, OptProfile::Standard),
    (0x117143a278e9a631, OptProfile::Standard),
    (0x6318f669e4f17d65, OptProfile::Standard),
    (0x1af4a50c7fb40c97, OptProfile::Standard),
    (0x8cb27ccf2d50c606, OptProfile::Standard),
    (0x982f3cccd5c04294, OptProfile::Standard),
    (0x488b12f581b37bfc, OptProfile::Standard),
]
