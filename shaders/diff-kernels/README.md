# Known-answer kernels for `larp shader-diff known`

Small compute kernels of our own. Each is compiled twice: with the console compiler
(`LARP_CONSOLE_DXC`, local only, never in the repo) and run through the translator on WARP, and
with the PC compiler (`DXC`, else the newest Windows Kit's) and run on WARP directly. The same
source gives the same bytes on both or the translator has changed what the program computes.

Conventions: `[RootSignature(RS)]` with `#define RS "SRV(t0), UAV(u0)"` (root parameter 0 is the
input `ByteAddressBuffer t0`, parameter 1 the output `RWByteAddressBuffer u0`), entry `main`,
`cs_6_6`, group size 64 in x, indexed by `SV_DispatchThreadID.x` only. A first line
`// flags: -enable-16bit-types` adds compiler flags. A kernel named `wave_*` needs 64-lane
waves and is skipped on WARP (4 lanes).

A kernel with a `// expect-zero` line checks itself: every output dword must be 0 in both builds
(`f16_check`). Only those, and only when straight-line, may be run on the real card
(`larp shader-diff known --card`); everything else runs on WARP.

Run: `LARP_CONSOLE_DXC=<console dxc> larp shader-diff known [name-filter]` from the repo root.
Switch sets are tried by setting the translator's `LARP_SHADER_*` variables for the process.
