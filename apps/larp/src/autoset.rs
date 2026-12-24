//! The launcher's choices for this PC: a table of rules ([`RULES`]) from the PC scan's facts
//! (`pcscan.rs`) and the console the player picked to the switches the game starts with, each rule
//! with its reason and the evidence it rests on (our A/B runs and testers' logs). A rule is only
//! here with evidence; what the scan reads but no evidence decides yet is said in the log and left
//! at its default ([`NO_RULE`]).
//!
//! The player always wins. A rule gives:
//! - a setting of the game's (`texture_detail`): as an automatic default
//!   (`LARP_AUTO_SETTINGS`, `larp_hle::settings`), which settings.ini's value wins over and F10
//!   still changes; not given at all when settings.ini, options.ini or a switch of the player's
//!   sets it;
//! - a switch (`LARP_NAME=value`): not given when options.ini's `switches` or the environment the
//!   launcher was started with names it;
//! - a warning: a line in the logs, nothing changed (what the player chose stays);
//! - the console the question suggests (its default, and the choice when nobody can be asked).
//!
//! Every choice is said in the logs as `auto: X=Y because Z [evidence]`, and every one the player's
//! value won over too.
//!
//! The idea of a launcher that sets a PC up from its hardware: Ignition's "Detect" (github.com/
//! zro-zro-zro-zro/Ignition ed653a5, MIT, `LarpSettings.cs` `Detect`); its values are not taken
//! (they are not backed by runs of ours), only the shape: the card's facts in, the values with a
//! line on why out.

use crate::pcscan::{NVIDIA, Scan};

/// A fact a rule asks for; all of a rule's must hold. An empty list: every PC.
#[derive(Clone, Copy, Debug)]
pub enum If {
    /// The console the player picked.
    SeriesS,
    SeriesX,
    /// The game's card has this many MB of its own or fewer (and is known).
    CardMbAtMost(u64),
    /// The game's card has fewer MB of its own than this (and is known).
    CardMbBelow(u64),
    /// The game's card has more MB of its own than this (and is known).
    CardMbAbove(u64),
    /// The game's card is not an NVIDIA RTX of this series or later (a known series below it, or
    /// another vendor's card).
    NotRtxAtLeast(u32),
    /// The PC runs on its battery now.
    OnBattery,
    /// A laptop (`Scan::laptop`: the card's name, or a battery beside an integrated GPU).
    Laptop,
    /// The processor has fewer logical processors than this (and they were read).
    LogicalBelow(u32),
    /// The processor has at least this many logical processors (and they were read).
    LogicalAtLeast(u32),
    /// The game's card's name has this (upper case), and the card is known.
    CardNameHas(&'static str),
    /// The card's name has any of these in it (upper case).
    CardNameHasAny(&'static [&'static str]),
    /// Not a laptop.
    Desktop,
    /// The PC has less memory than this, MB (and it was read).
    RamMbBelow(u64),
    /// The player's settings.ini sets this key to one of these values.
    PlayerSets(&'static str, &'static [&'static str]),
    /// Nothing of the player's (settings.ini, options.ini, a switch) sets this key, or the
    /// setting's variable, to one of these values.
    PlayerLeaves(&'static str, &'static [&'static str]),
    /// Something of the player's (settings.ini, options.ini, a switch) sets this key, or the
    /// setting's variable, to one of these values.
    PlayerChose(&'static str, &'static [&'static str]),
}

/// What a rule does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Then {
    /// The console question suggests the Series S.
    SuggestSeriesS,
    /// A setting of the game's (settings.ini's key and value), given as an automatic default.
    Setting(&'static str, &'static str),
    /// A switch of the layer's.
    Switch(&'static str, &'static str),
    /// A line in the logs, nothing changed.
    Warn(&'static str),
}

pub struct Rule {
    pub id: &'static str,
    pub when: &'static [If],
    pub then: Then,
    /// Why, in one line.
    pub why: &'static str,
    /// Where the evidence is.
    pub source: &'static str,
}

/// The switch the 12 GB class's rules wait for (`idle-step-12gb`, `frame-generation-12gb`,
/// `heap-lanes-12gb`, `tile-moves-12gb`, `texture-compaction-near-12gb`, `large-card-hold-12gb`):
/// `LARP_AUTO_12GB=1` in options.ini's switches or the launcher's environment. Unset, a 12 GB card
/// starts as it did before them, except for the three heap switches (`heap-lanes-12gb`,
/// `tile-moves-12gb`, `texture-compaction-near-12gb`): those are on unless the gate is `0` (12-18:
/// 0.5 GB less on the card for an hour, same frame times and pictures; the owner keeps an
/// improvement whose picture stays perfect).
pub const GATE_12GB: &str = "LARP_AUTO_12GB";

/// The switch the 16 GB class's rules wait for (`heap-lanes-16gb`, `tile-moves-16gb`,
/// `texture-compaction-near-16gb`): `LARP_AUTO_16GB=1` in options.ini's switches or the launcher's
/// environment. Since 12-18 they are on unless it is `0` (`LARP_AUTO_16GB=0` turns them off): 0.6 GB
/// less on the card, the same pictures.
pub const GATE_16GB: &str = "LARP_AUTO_16GB";

/// The rules, in order: the first rule that gives a setting or a switch decides it.
pub static RULES: &[Rule] = &[
    Rule {
        id: "console-small-card",
        when: &[If::CardMbAtMost(8704)],
        then: Then::SuggestSeriesS,
        why: "a card with 8.5 GB or less of its own: the testers' 8 GB cards (RTX 5050 and RTX 3070 laptops) \
              filled their memory even as a Series S",
        source: "tester logs 12-08 to 12-10 (t5050-1210b, 1210-z1); fps-loop NOTES 12-10 03:15",
    },
    Rule {
        id: "dred-faults",
        when: &[],
        then: Then::Switch("LARP_D3D12_DRED", "faults"),
        why: "a driver reset names the faulting page at no measurable cost; full breadcrumbs (1) make every \
              command about 10x dearer on the card",
        source: "RTX 5080 bench 12-06 (dred-modes 55eb3b0)",
    },
    Rule {
        id: "sections-2mb",
        when: &[],
        then: Then::Switch("LARP_SECTION_MB", "2"),
        why: "physical pages in 2 MiB sections: one large section let Windows' large-page worker stall the \
              open world for 0.5-1 s",
        source: "runs sm1-sm4 11-28 (0-2 frames over 150 ms against 20-116)",
    },
    Rule {
        id: "long-frame-stacks",
        when: &[],
        then: Then::Switch("LARP_STALL_MS", "70"),
        why: "every thread's stack in the log when an in-world frame runs 70 ms (16 at most a run): a tester's               once-a-second 80 ms hitch since build 22 does not happen here, so the log has to say what it is",
        source: "tester log build 29 12-10 (9950X3D, 240 Hz, DLSS frame generation); fps-loop NOTES 12-10 16:40",
    },
    Rule {
        id: "long-frame-load",
        when: &[],
        then: Then::Switch("LARP_FRAME_LOAD", "1"),
        why: "for each in-world frame of 40 ms or more (200 at most), the processor time of each kind of thread, the page faults and the disk reads beside the ordinary frames': the owner's drops were mostly the title's update thread waiting on its own jobs (12-21 stack dumps), and the stacks cannot tell slower jobs from page faults or descheduling",
        source: "owner play logs 12-21 (play-prev.log: 66 of 79 long frames title-cpu); titlecpu analysis 12-21",
    },
    Rule {
        id: "textures-s-6gb",
        when: &[If::SeriesS, If::CardMbAtMost(6656)],
        then: Then::Setting("texture_detail", "2"),
        why: "a Series S title assumes about 8 GB for its graphics; this card has 6.5 GB or less",
        source: "the launcher's card table (builds 10-27); 8 GB testers at 1 level down still reached their budget",
    },
    Rule {
        id: "textures-s-8gb",
        when: &[If::SeriesS, If::CardMbAtMost(8704)],
        then: Then::Setting("texture_detail", "1"),
        why: "a Series S title assumes about 8 GB for its graphics; this card has 8.5 GB or less and the \
              system's budget is under that",
        source: "the launcher's card table (builds 10-27); RTX 5050 laptop tester (budget 7142 MB, 1210-z1)",
    },
    Rule {
        id: "textures-x-8gb",
        when: &[If::SeriesX, If::CardMbAtMost(8704)],
        then: Then::Setting("texture_detail", "2"),
        why: "a Series X title assumes about 13 GB for its graphics; this card has 8.5 GB or less",
        source: "the launcher's card table (builds 10-27)",
    },
    Rule {
        id: "textures-x-12gb",
        when: &[If::SeriesX, If::CardMbAtMost(12800)],
        then: Then::Setting("texture_detail", "1"),
        why: "a Series X title assumes about 13 GB for its graphics; this card has 12.5 GB or less",
        source: "the launcher's card table (builds 10-27); RTX 4070 Ti tester at 11.5 of 12.3 GB (12-09)",
    },
    // Nothing above the console's own values (the user, 12-17): the Series S's 1024x512 water
    // (crisp-water-s-small-card), its two thirds on 8.5-11.5 GB cards (crisp-scale-s-10gb) and the
    // Series X look on a Series S of 16 GB (x-look-s-16gb), all from 12-11 to 12-17, are gone, as are
    // two thirds and Ray Reconstruction by default on Series S cards of 11.5 GB or more (larp-gpu).
    Rule {
        id: "wires-solid-plain-dlss",
        // Ray Reconstruction and the title's own upscaler average the holes out and would draw the
        // whole wires too dark; FSR was not looked at.
        when: &[If::CardNameHas("RTX"), If::PlayerLeaves("upscaler", &["off", "0", "fsr", "2", "dlss rr", "3"]), If::PlayerLeaves("LARP_DLSS_RR", &["1"])],
        then: Then::Switch("LARP_WIRES_SOLID", "3"),
        why: "the title draws near overhead wires with half their pixels missing in every frame, which plain DLSS shows as dotted lines in motion",
        source: "RTX 5080 bench 12-22 (fm-w1, fm-w2, fm-k0 against fm-rr by day, fn-k against fn-rr by night)",
    },
    Rule {
        id: "console-mip-bias",
        // Every PC. Until 12-15 cards under 11.5 GB got LARP_MIP_SECOND_FIX=1 (crisp-mip-small-card).
        when: &[],
        then: Then::Switch("LARP_MIP_SECOND_FIX", "0"),
        why: "the textures are sampled with the title's own upscaler bias, log2(render / output) - 1 (-2 at \
              half, -1.58 at two thirds), as the console's samplers take it; the +1 correction once given to \
              cards under 11.5 GB saved no card memory (the streamer picks levels from the render size, not \
              the samplers' bias) and made textures one level softer than the console's",
        source: "visual review 12-15 U1; sampler.rs level_bias and corrected_second; dlss.rs set_stream_scale",
    },
    // Low settings, more fps (12-12): the player's choice (Settings, Picture, Look, or Best settings
    // for this PC), never automatic: "keep the normal option what we've been playing up to until now"
    // (the user). Normal stays the default. With it on, the console's own half size and DLSS K come
    // with the low look's eight title settings (LARP_LOW_LOOK=1, written by the game). For the RTX
    // 5050 laptop: card 36.8 ms a frame at the median (98% busy), 1120x624 from Light's 0.58 floor.
    // Savings are ESTIMATES (fps-loop lowend-1212.md), not A/B runs.
    Rule {
        id: "low-settings-console-size",
        when: &[If::PlayerChose("LARP_LOW_LOOK", &["1"])],
        then: Then::Setting("render_scale_floor", "0"), // none
        why: "Low settings, more fps: Light mode's render floor (0.58 each side) renders 35% more pixels than the \
              console's own half size (the RTX 5050 laptop: 1120x624 instead of 960x544 at 1080p); the console's \
              own size: est. 2-5 ms and 26% less render-target memory",
        source: "fps-loop lowend-1212.md item 0 (5050 build 37 log); light.rs PRESET.render_floor",
    },
    Rule {
        id: "light-console-size",
        when: &[If::CardMbAtMost(8704), If::PlayerChose("light_mode", &["on", "1"])],
        then: Then::Setting("render_scale_floor", "0"), // none
        why: "Light mode on a card of 8.5 GB or less keeps the console's own render size: its floor of 0.58 each \
              side renders 35% more pixels than a Series S does, on a card already fully busy with its memory full",
        source: "RTX 5050 laptop tester logs (card 98% busy; build 54: 31.0 ms a frame with Light on); light.rs \
                 PRESET.render_floor; light1 12-11",
    },
    Rule {
        id: "low-settings-dlss-k",
        when: &[If::PlayerChose("LARP_LOW_LOOK", &["1"])],
        then: Then::Setting("dlss_model", "11"), // K
        why: "Low settings, more fps: at the console's half size the automatic model is the heavier M; K is the \
              lighter transformer model: est. 0.3-0.8 ms on a laptop card, slightly less crisp",
        source: "fps-loop lowend-1212.md item 1; DLSS evaluation 0.556 ms with M on the 5080 at S 1080p",
    },
    Rule {
        id: "low-settings-suggested-laptop-8gb",
        when: &[If::CardMbAtMost(8704), If::Laptop, If::PlayerLeaves("LARP_LOW_LOOK", &["1"])],
        then: Then::Warn(
            "a laptop card of 8 GB runs the game at about 30 fps with the card fully busy: Low settings, more fps \
             (Settings, Picture, Look) trades some picture for an estimated 4-11 ms a frame; Normal keeps today's settings",
        ),
        why: "the RTX 5050 laptop: 28-32 fps, card 98% busy, 36.8 ms median (build 37 log); the low settings are \
              the player's choice",
        source: "fps-loop lowend-1212.md",
    },
    Rule {
        id: "series-x-small-card",
        when: &[If::SeriesX, If::CardMbAtMost(8704)],
        then: Then::Warn(
            "Xbox Series X on a card of 8.5 GB or less: the game is likely to run out of card memory and slow \
             down; Series S is suggested for it (choose it on the Play page)",
        ),
        why: "the testers' 8 GB cards filled their memory even as a Series S",
        source: "tester logs 12-08 to 12-10 (t5050-1210b, 1210-z1)",
    },
    Rule {
        id: "card-margin-5050",
        when: &[If::CardNameHas("RTX 5050")],
        then: Then::Switch("LARP_CARD_MARGIN_MB", "128"),
        why: "the layer's target is the system's budget less 128 MB in place of a sixteenth (395 MB of an RTX 5050 \
              laptop's 6,311): its desktop runs on the processor's GPU, so the card has 1.4 GB more than the budget \
              before anything pages; the tester's peak (5,938 MB) took three texture levels that freed nothing",
        source: "tester log build 54 12-17 (5,938 of 6,317 MB at most, the PC's shared memory flat: nothing paged); \
                 cardmem8-1217 bench with a card-memory ballast (7.7 and 6.2 GB of the card's own: 0-1.7 long frames a \
                 minute, the same with 128)",
    },
    Rule {
        id: "give-back-5050",
        when: &[If::CardNameHas("RTX 5050")],
        then: Then::Switch("LARP_GIVE_BACK", "1"),
        why: "over the target the layer first gives back its own free heap space (compacts the streamed textures' \
              heaps and lets them go: 367 MB in 5 s in the bench) and takes texture levels only after; without it \
              the levels freed nothing the system counts (the bytes stayed free in the heaps)",
        source: "tester log build 54 12-17 (5,938 MB before and after three levels, 685-856 MB free in the heaps); \
                 cardmem8-1217 bench cm8u-gb (same long frames as without)",
    },
    Rule {
        id: "async-compute-off-laptop",
        when: &[If::Laptop, If::LogicalBelow(24)],
        then: Then::Switch("LARP_ASYNC_COMPUTE", "0"),
        why: "no async compute on a laptop with fewer than 24 logical processors: its processor, not its card, ends the frame \
              (RTX 3070 laptop with 20, build 57: card 21.4 ms against \
              the title's processor time 28.8 ms over a whole session, the card never the longer), and async compute adds 0.4-1 ms \
              of processor time a frame (more submissions, recorders waiting on the title's in-order commit) for 0.4-0.65 ms of \
              card time; on a processor-bound frame that is a loss (the owner PC held to 1280x720: 15.9 -> 16.9 ms). With 24 it \
              stays on: the RTX 5050 laptop (i7-14650HX) waits for its card in 64 % of its frames (build 56, async compute on: \
              26.4 ms a frame over 42 minutes; build 54 without it: 31.0)",
        source: "tester logs 12-17 (3070 laptop, i7-12700H; 5050 laptop, i7-14650HX, 1217b, c and e); asynccpu-1217 runs (perf-1216\\asynccpu; gamemem notes async-compute.md)",
    },
    Rule {
        id: "async-compute-off-few-processors",
        when: &[
            If::Desktop,
            If::LogicalBelow(12),
            If::CardNameHasAny(&["RTX 4070 TI", "RTX 4080", "RTX 4090", "RTX 5070 TI", "RTX 5080", "RTX 5090"]),
        ],
        then: Then::Switch("LARP_ASYNC_COMPUTE", "0"),
        why: "a strong card beside fewer than 12 logical processors waits for them: without async compute a frame of the street takes \
              0.73 +- 0.14 ms less and its processor time 4.5 +- 1.3 ms less, the water's the same within the error (RTX 5080 with 8, \
              Series S at 720p). The card pays 0.3-0.5 ms for it, so a weaker card keeps async compute",
        source: "as14 12-22, three pairs in turn, the second test PC (perf-1221\\AFTER-65.md)",
    },
    Rule {
        id: "index-data-step",
        when: &[
            If::Desktop,
            If::LogicalAtLeast(12),
            If::CardNameHasAny(&["RTX 4080", "RTX 4090", "RTX 5070 TI", "RTX 5080", "RTX 5090"]),
        ],
        then: Then::Switch("LARP_MESHVS_INDEXED", "2"),
        why: "mesh groups drawn with shared corners: a frame of the street takes 1.33 +- 0.05 ms less where the card ends the \
              frame, the water's 0.21 +- 0.12 less, the pictures the same (RTX 5080, Series X at 2560x1440). It costs about 10 ms \
              of processor time a frame over all threads (the driver's background shader work), so a PC with fewer than 12 \
              logical processors, a laptop or a weaker card keeps the title's form. Only an RTX 5080 was tried, the others are \
              taken to be like it; 12 GB cards wait until their device removals are explained",
        source: "tc runs 12-22, three pairs in turn in build 66's program (perf-1221\\indexed\\DESIGN.md)",
    },
    Rule {
        id: "soft-rt-gtx",
        when: &[If::CardNameHas("GTX")],
        then: Then::Switch("LARP_SOFT_RT", "1"),
        why: "software ray tracing named when the game starts on a GTX card (no DXR tier 1.1: the layer would find that only \
              once its device is made, after the replacement shaders were chosen): the four shadow-ray passes that do not \
              translate then run their no-query variant (every ray misses) instead of being refused by the card and \
              dropped every frame, their shadow masks left as they were",
        source: "GTX 1660 Ti tester log build 61 12-20 (tier 1.0; 002e93a6cc2aa355, 0e64f14fae060d04, 96ccb14ef981fd85, \
                 dbdbf36298727135 refused 'The parameter is incorrect', no fallback translation); soft-RT runs on the second \
                 bench PC (room20-1221)",
    },
    Rule {
        id: "soft-rt-miss-gtx",
        when: &[If::CardNameHas("GTX")],
        then: Then::Switch("LARP_SOFT_RT_MISS", "1"),
        why: "under software ray tracing every node test answers an empty node, so the title's walks end at their first \
              node: they walked unbuilt structure memory up to 2^20 steps a lane, and the card was removed",
        source: "GTX 1660 Ti tester log build 61 12-20 (5 device removals in crashes.log, region errors at structure pages \
                 beside buffers the GPU owns); corpus check 59 of 64 node-test programs validate (12-21); soft-RT runs on \
                 the second bench PC (room20-1221)",
    },
    Rule {
        id: "rt-positions-small-card",
        when: &[If::CardMbAtMost(8704)],
        then: Then::Switch("LARP_RT_POSITIONS", "0"),
        why: "no copies of triangle positions for ray tracing on a card with 8.5 GB or less: 55-75 MB less card \
              memory (noon stops 143 -> 87 MB, drive 200 -> 123 MB as a Series S); the reflections of water, glass \
              and the house deck in daylight looked the same at full size, and no frame cost showed",
        source: "rtpool-1217 runs 12-17 (nine Series S runs on both bench PCs, 0 errors; pkgs\\rtpool\\rtpos-reflections.png)",
    },
    Rule {
        id: "frame-generation-small-card",
        when: &[If::CardMbBelow(10240), If::PlayerSets("frame_generation", &["2x", "3x", "4x", "1", "2", "3"])],
        // A warning only since 12-12 (the user: "let people do what they want"): until then it
        // turned frame generation off on a small card although settings.ini had it on.
        then: Then::Warn(
            "frame generation on a card under 10 GB: it takes 0.3-0.7 GB of card memory of its own and the testers' \
             8 GB cards slowed down with it; kept on as you chose (F10, Picture, Frame generation turns it off)",
        ),
        why: "frame generation takes 0.3-0.7 GB of card memory of its own (1.8 GB outside the layer's pools at 4x \
              against 0.8-1.2 GB without) and the testers' 8 GB cards collapsed with it on: RTX 5050 laptop 50.1 ms \
              a frame and 548 long frames a minute at 2x against 33.4 ms without, Streamline out of card memory; \
              RTX 3070 laptop with FSR's: 46 ms",
        source: "fps-loop NOTES 12-09 (01:25, t20, 19:35 tester logs); rework STUTTER.md fix 2 (b28, b29)",
    },
    // The 12 GB class (a card of more than 10 GB and 12.5 GB or less of its own; the system's
    // budget of it is 10.2 to 11.3 GB). Its rules wait for `LARP_AUTO_12GB=1` ([`GATE_12GB`]) in
    // options.ini's switches or the environment: off until a 12 GB card has played with them.
    Rule {
        id: "idle-step-12gb",
        when: &[If::CardMbAbove(10240), If::CardMbAtMost(12800), If::PlayerChose(GATE_12GB, &["1"])],
        then: Then::Switch("LARP_PRESSURE_IDLE", "1"),
        why: "a 12 GB card over its budget gives back what the layer holds idle on it (part-filled heaps               compacted, empty ones and spares let go) before a texture level more is taken: a tester's RTX 4070               Ti stood over its budget of about 10.5 GB in 431 of 582 ten-second spans with 1.2-2.7 GB free in               the layer's own heaps, two texture levels taken and frame generation switched off, and the play               ended with the device removed",
        source: "tester log build 53 12-16 (RTX 4070 Ti, 1920x1080, 98 min); perf-1216 cardmem12-1217.md",
    },
    Rule {
        id: "frame-generation-12gb",
        when: &[
            If::SeriesX,
            If::CardMbAbove(10239),
            If::CardMbAtMost(12800),
            If::PlayerSets("frame_generation", &["2x", "3x", "4x", "1", "2", "3"]),
            If::PlayerChose(GATE_12GB, &["1"]),
        ],
        then: Then::Warn(
            "frame generation as an Xbox Series X on a card of 12.5 GB or less: the game alone fills this card's              memory and frame generation takes 0.2-0.7 GB more, so in a long play textures lose detail and frame              generation is switched off when the card is full; kept on as you chose (F10, Picture, Frame generation              turns it off; the Series S on the Play page needs about 5 GB less)",
        ),
        why: "a tester's RTX 4070 Ti (12 GB) at 1920x1080 with 2x went over its budget 10 minutes into a play: two               texture levels were taken and frame generation switched off (0.2 GB came back), and the card stayed               over to the end",
        source: "tester log build 53 12-16 (RTX 4070 Ti, 98 min); perf-1216 cardmem12-1217.md",
    },
    // The same two switches for the 8 GB class, whose cards fill first. No gate: a value in
    // options.ini's switches comes before a rule's as everywhere. Not the third (textures moved
    // near the target): the console's own texture sizes leave little there.
    Rule {
        id: "heap-lanes-8gb",
        when: &[If::CardMbAtMost(8704)],
        then: Then::Switch("LARP_HEAP_LANES", "1"),
        why: "as heap-lanes-12gb: a tester's RTX 5050 laptop (8 GB) held 0.5-0.8 GB free in placed-buffer heaps of mixed \
              pieces through half an hour of give-back mode, with 300 frames of over 50 ms in its worst ten minutes",
        source: "tester log build 66 12-22 (RTX 5050 laptop, Series S at 1920x1080); f8-off / f8-on 12-22 (perf-1221\\indexed\\full8.sh)",
    },
    Rule {
        id: "tile-moves-8gb",
        when: &[If::CardMbAtMost(8704)],
        then: Then::Switch("LARP_TILE_COMPACT", "1"),
        why: "as tile-moves-12gb: with the rule above the emptiest heap of geometry and positions chunks is emptied and goes back",
        source: "tester log build 66 12-22 (RTX 5050 laptop, Series S at 1920x1080); f8-off / f8-on 12-22 (perf-1221\\indexed\\full8.sh)",
    },
    // The layer's own free heap space given back near the target (cardmem-big-1218): three
    // switches that work together, on unless the gate is `0`.
    Rule {
        id: "heap-lanes-12gb",
        when: &[If::CardMbAbove(10240), If::CardMbAtMost(12800), If::PlayerLeaves(GATE_12GB, &["0"])],
        then: Then::Switch("LARP_HEAP_LANES", "1"),
        why: "the card's placed-buffer heaps hold one kind of piece each (placed buffers, geometry chunks, \
              positions, structure tiles), so a heap is not kept by one piece of another kind's life: a tester's \
              RTX 4070 Ti held 1.7 GB free in heaps of mixed pieces while texture levels were taken",
        source: "tester log build 53 12-16; perf-1216 cardmem-big-1218.md (cmb-base2 / cmb-new2, an hour each)",
    },
    Rule {
        id: "tile-moves-12gb",
        when: &[If::CardMbAbove(10240), If::CardMbAtMost(12800), If::PlayerLeaves(GATE_12GB, &["0"])],
        then: Then::Switch("LARP_TILE_COMPACT", "1"),
        why: "within 1 GB of the target the geometry and positions chunks move out of their emptiest heap, which \
              then goes back: an hour as the tester's settings on an emulated 12 GB card held 512 MB less on \
              the card (8,410 against 8,922 MB) with the same frame times and pictures",
        source: "perf-1216 cardmem-big-1218.md (cmb-base2 / cmb-new2, 12-18)",
    },
    Rule {
        id: "texture-compaction-near-12gb",
        when: &[If::CardMbAbove(10240), If::CardMbAtMost(12800), If::PlayerLeaves(GATE_12GB, &["0"])],
        then: Then::Switch("LARP_TEXHEAP_COMPACT_NEAR", "1"),
        why: "within 1 GB of the target the streamed textures' heaps are compacted as on cards of 10 GB or less: \
              0.45-1.2 GB was free in them on the tester's 4070 Ti",
        source: "tester log build 53 12-16; perf-1216 cardmem-big-1218.md (cmb-new2)",
    },
    Rule {
        id: "large-card-hold-12gb",
        when: &[If::CardMbAbove(10240), If::CardMbAtMost(12800), If::PlayerChose(GATE_12GB, &["1"])],
        then: Then::Switch("LARP_SMALL_HOLD", "1"),
        why: "the card keeps the large card's memory steps while other programs hold some of it: its budget sits \
              just over the 10 GB line (a tester's 10,514 MB), so a browser or a call taking 0.3 GB made it a \
              small card (a texture level more with frame generation, levels at the target, frame generation off \
              first) for as long as they held it; now only a budget under 9 GB does",
        source: "perf-1216 cardmem-big-1218.md (cmb-c-base, 12-18)",
    },
    // The 16 GB class (more than 12.5 GB and 16.5 GB or less of its own; the system's budget of
    // it is 13.9 to 15.2 GB): the same three switches, on unless their own gate is `0`
    // (`LARP_AUTO_16GB=0`, [`GATE_16GB`]). No hold: its budget is far from the 10 GB line.
    Rule {
        id: "heap-lanes-16gb",
        when: &[If::CardMbAbove(12800), If::CardMbAtMost(16896), If::PlayerLeaves(GATE_16GB, &["0"])],
        then: Then::Switch("LARP_HEAP_LANES", "1"),
        why: "a 16 GB tester's card held 1.4-1.6 GB free in the layer's placed-buffer heaps for 20 minutes, through \
              four give-backs, and three texture levels and frame generation were taken with 1.5 GB free in all; \
              one kind of piece a heap lets the emptiest go",
        source: "tester log build 59 12-18 (16 GB card, 2560x1440, DLSS RR, FG 2x); perf-1216 cardmem-big-1218.md \
                 (cmb-16-base / cmb-16-new)",
    },
    Rule {
        id: "tile-moves-16gb",
        when: &[If::CardMbAbove(12800), If::CardMbAtMost(16896), If::PlayerLeaves(GATE_16GB, &["0"])],
        then: Then::Switch("LARP_TILE_COMPACT", "1"),
        why: "within 1 GB of the target the geometry and positions chunks move out of their emptiest heap, which \
              then goes back: as the 16 GB tester's settings on an RTX 5080 the card held 0.6 GB less at 5 and 10 \
              minutes (12,943 and 12,829 MB against 13,575 and 13,441) with the same pictures",
        source: "perf-1216 cardmem-big-1218.md (cmb-16-base / cmb-16-new, 12-18)",
    },
    Rule {
        id: "texture-compaction-near-16gb",
        when: &[If::CardMbAbove(12800), If::CardMbAtMost(16896), If::PlayerLeaves(GATE_16GB, &["0"])],
        then: Then::Switch("LARP_TEXHEAP_COMPACT_NEAR", "1"),
        why: "within 1 GB of the target the streamed textures' heaps are compacted as on cards of 10 GB or less",
        source: "perf-1216 cardmem-big-1218.md (cmb-16-new, 12-18)",
    },
    Rule {
        id: "multi-frame-generation",
        when: &[If::NotRtxAtLeast(50), If::PlayerSets("frame_generation", &["3x", "4x", "2", "3"])],
        then: Then::Warn(
            "frame generation 3x or 4x (settings.ini) needs an RTX 50 card; on this card set 2x or off \
             (F10, Picture, Frame generation)",
        ),
        why: "a tester's RTX 4070 SUPER with 4x in its settings flickered until the setting was reset",
        source: "fps-loop NOTES 12-09 (tester issues)",
    },
    Rule {
        id: "on-battery",
        when: &[If::OnBattery],
        then: Then::Warn("on battery power: plug the laptop in for the game; on battery the card and the processor run slower"),
        why: "the testers' laptop cards already ran power-bound on mains (31-50 W at 99 % busy); on battery \
              Windows and the driver lower that further",
        source: "tester logs 12-10 (1210-b, t5050-1210)",
    },
    Rule {
        id: "ram-under-20gb",
        when: &[If::RamMbBelow(20 * 1024)],
        then: Then::Warn(
            "less than 20 GB of RAM: the game's own memory reached 23-27 GB on 32 GB PCs, so Windows will page \
             it to disk; keep the pagefile System managed and close other programs",
        ),
        why: "private memory of 22.9 GB (RTX 5050 laptop tester) and 27 GB (our PC) in play",
        source: "fps-loop NOTES 12-09 user session, 12-10 03:15",
    },
];

/// What the scan reads but no rule decides yet, and the defaults no rule changes on purpose (the
/// console's own), said in the log with why the default stays.
pub static NO_RULE: &[(&str, &str)] = &[
    (
        "the processor's cores (count, hybrid, X3D)",
        "the game binds its threads to the better cores and sizes its pipeline workers from the logical \
         processors itself (LARP_CORES, LARP_PIPELINE_BACKGROUND_WORKERS); no A/B shows a better value per CPU",
    ),
    (
        "the frame-rate cap",
        "60, twice the console's 30: no log of a tester's or ours shows a PC class holding more than 60 in play",
    ),
    (
        "the display's refresh and variable refresh",
        "the fix for uneven frames is variable refresh in the driver (G-Sync or FreeSync), the player's setting; \
         a refresh-locked pace held 28 fps in our runs and is not a default",
    ),
    ("an AMD or Intel card", "no runs of ours or testers' on them yet; the layer picks its vendor paths itself"),
    ("two GPUs", "the game runs on the high-performance one itself (LARP_ADAPTER)"),
    (
        "sharpening after the upscaler (upscaler_sharpening)",
        "off on every card, as on the console: the title's FidelityFX dispatch asks for sharpness 0 and its own \
         sharpening never runs with an upscaler (larp-gpu sharpen.rs). Until 12-15 the Series S mode on cards under \
         11.5 GB got 0.2 (crisp-sharpening-s-small-card), which sharpened the denoisers' leftover speckle too (not captured); \
         off saves those cards about 30 MB and a short output-sized pass",
    ),
];

/// What the player set: settings.ini's options (not `default`), options.ini's choices that stand
/// for a setting, and the switches of options.ini and of the environment.
#[derive(Clone, Debug, Default)]
pub struct Player {
    /// (setting key or `LARP_` name, value, where it was set).
    pub given: Vec<(String, String, String)>,
}

impl Player {
    fn find(&self, name: &str) -> Option<&(String, String, String)> {
        self.given.iter().rev().find(|(n, _, _)| n.eq_ignore_ascii_case(name))
    }

    pub fn add(&mut self, name: &str, value: &str, from: &str) {
        self.given.push((name.to_owned(), value.to_owned(), from.to_owned()));
    }

    /// settings.ini's options with a value other than `default`, from its text (UTF-8; a UTF-16
    /// file is decoded by its byte order mark).
    pub fn read_settings(&mut self, bytes: &[u8]) {
        let text = match bytes {
            [0xff, 0xfe, rest @ ..] => {
                String::from_utf16_lossy(&rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>())
            }
            [0xfe, 0xff, rest @ ..] => {
                String::from_utf16_lossy(&rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>())
            }
            _ => String::from_utf8_lossy(bytes).into_owned(),
        };
        for line in text.lines() {
            let t = line.trim().trim_start_matches('\u{feff}');
            if t.is_empty() || t.starts_with([';', '#', '[']) {
                continue;
            }
            let Some((k, v)) = t.split_once('=') else { continue };
            let v = v.split([';', '#']).next().unwrap_or("").trim();
            if !v.is_empty() && !v.eq_ignore_ascii_case("default") {
                self.add(k.trim(), v, "settings.ini");
            }
        }
    }
}

/// The launcher's choices for this start.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Decision {
    /// settings.ini's keys and values for `LARP_AUTO_SETTINGS`.
    pub settings: Vec<(&'static str, &'static str)>,
    /// `LARP_` switches.
    pub switches: Vec<(&'static str, &'static str)>,
    /// The `auto:` lines for the logs.
    pub lines: Vec<String>,
}

impl Decision {
    /// `LARP_AUTO_SETTINGS`'s value: `key=value` separated by commas; `None` when there is none.
    pub fn auto_settings(&self) -> Option<String> {
        (!self.settings.is_empty()).then(|| self.settings.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(","))
    }
}

/// Whether `cond` holds on this PC for this console (`None`: not chosen yet, no console fact holds).
fn holds(cond: If, scan: &Scan, series_s: Option<bool>, player: &Player) -> bool {
    let card = scan.card_mb();
    match cond {
        If::SeriesS => series_s == Some(true),
        If::SeriesX => series_s == Some(false),
        If::CardMbAtMost(mb) => card > 0 && card <= mb,
        If::CardMbBelow(mb) => card > 0 && card < mb,
        If::CardMbAbove(mb) => card > 0 && card > mb,
        If::NotRtxAtLeast(series) => match &scan.card {
            Some(c) if c.vendor == NVIDIA => c.rtx_series().is_some_and(|s| s < series) || !c.name.to_ascii_uppercase().contains("RTX"),
            Some(_) => true,
            None => false,
        },
        If::OnBattery => scan.on_battery(),
        If::Laptop => scan.laptop().is_some(),
        If::LogicalBelow(n) => scan.topology.as_ref().is_some_and(|t| t.logical > 0 && t.logical < n),
        If::LogicalAtLeast(n) => scan.topology.as_ref().is_some_and(|t| t.logical >= n),
        If::CardNameHas(part) => scan.card.as_ref().is_some_and(|c| c.name.to_ascii_uppercase().contains(part)),
        If::CardNameHasAny(parts) => scan.card.as_ref().is_some_and(|c| {
            let name = c.name.to_ascii_uppercase();
            parts.iter().any(|part| name.contains(part))
        }),
        If::Desktop => scan.laptop().is_none(),
        If::RamMbBelow(mb) => scan.ram_mb > 0 && scan.ram_mb < mb,
        If::PlayerSets(key, values) => {
            player.find(key).is_some_and(|(_, v, from)| from == "settings.ini" && values.iter().any(|w| w.eq_ignore_ascii_case(v)))
        }
        If::PlayerLeaves(key, values) => !player
            .find(key)
            .or_else(|| setting_env(key).and_then(|e| player.find(e)))
            .is_some_and(|(_, v, _)| values.iter().any(|w| w.eq_ignore_ascii_case(v))),
        If::PlayerChose(key, values) => player
            .find(key)
            .or_else(|| setting_env(key).and_then(|e| player.find(e)))
            .is_some_and(|(_, v, _)| values.iter().any(|w| w.eq_ignore_ascii_case(v))),
    }
}

fn applies(rule: &Rule, scan: &Scan, series_s: Option<bool>, player: &Player) -> bool {
    rule.when.iter().all(|&c| holds(c, scan, series_s, player))
}

/// The console the question suggests: the Series S when a [`Then::SuggestSeriesS`] rule holds,
/// and the line that says why.
pub fn suggest(scan: &Scan) -> (bool, Option<String>) {
    let player = Player::default();
    match RULES.iter().find(|r| r.then == Then::SuggestSeriesS && applies(r, scan, None, &player)) {
        Some(r) => (true, Some(format!("auto: console suggested: Xbox Series S because {} [{}] ({})", r.why, r.source, r.id))),
        None => (false, None),
    }
}

/// A setting's environment variable and a value's text, from the game's settings table.
fn setting_env(key: &str) -> Option<&'static str> {
    larp_game::settings::SETTINGS.iter().find(|s| s.key == key).and_then(|s| s.env)
}

fn setting_text(key: &str, value: &str) -> String {
    let n = value.parse::<f64>().ok();
    larp_game::settings::SETTINGS
        .iter()
        .find(|s| s.key == key)
        .and_then(|s| s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(value) || n.is_some_and(|n| (c.value - n).abs() < 1e-4)))
        .map_or_else(|| value.to_owned(), |c| c.text.to_owned())
}

/// The settings, switches and warnings for this PC as this console, the player's values kept.
pub fn decide(scan: &Scan, series_s: bool, player: &Player) -> Decision {
    let mut d = Decision::default();
    let mut decided: Vec<&'static str> = Vec::new();
    for rule in RULES.iter().filter(|r| applies(r, scan, Some(series_s), player)) {
        let because = format!("because {} [{}] ({})", rule.why, rule.source, rule.id);
        match rule.then {
            Then::SuggestSeriesS => {}
            Then::Warn(text) => d.lines.push(format!("auto: warning: {text}; {because}")),
            Then::Setting(key, value) => {
                if decided.contains(&key) {
                    continue;
                }
                decided.push(key);
                let shown = setting_text(key, value);
                let player_value = player.find(key).or_else(|| setting_env(key).and_then(|e| player.find(e)));
                match player_value {
                    Some((name, v, from)) => d.lines.push(format!(
                        "auto: {key} left to the player: {from} has {name}={v} (the scan's choice was {shown}, {because})"
                    )),
                    None => {
                        d.settings.push((key, value));
                        d.lines.push(format!("auto: {key}={shown} (a default for this PC; F10 changes it) {because}"));
                    }
                }
            }
            Then::Switch(name, value) => {
                if decided.contains(&name) {
                    continue;
                }
                decided.push(name);
                match player.find(name) {
                    Some((_, v, from)) => {
                        d.lines.push(format!("auto: {name} left to the player: {from} has {name}={v} (the scan's choice was {value}, {because})"))
                    }
                    None => {
                        d.switches.push((name, value));
                        d.lines.push(format!("auto: {name}={value} {because}"));
                    }
                }
            }
        }
    }
    for (fact, why) in NO_RULE {
        d.lines.push(format!("auto: no rule for {fact}: {why}; the default stays"));
    }
    d
}

/// What the rules give for this PC and console, for a settings page: `(name, value, why)` with the
/// name a settings key or a `LARP_` switch, the first rule per name deciding (as [`decide`]).
pub fn recommendations(scan: &Scan, series_s: bool) -> Vec<(String, String, String)> {
    let player = Player::default();
    let mut out: Vec<(String, String, String)> = Vec::new();
    for rule in RULES.iter().filter(|r| applies(r, scan, Some(series_s), &player)) {
        let (name, value) = match rule.then {
            Then::Setting(k, v) | Then::Switch(k, v) => (k, v),
            _ => continue,
        };
        if out.iter().any(|(n, _, _)| n == name) {
            continue;
        }
        out.push((name.to_owned(), value.to_owned(), format!("{}.", rule.why.trim_end_matches('.'))));
    }
    out
}

/// The rules' warnings for this PC and console (`Then::Warn`), for a settings page.
pub fn warnings(scan: &Scan, series_s: bool) -> Vec<&'static str> {
    let player = Player::default();
    RULES
        .iter()
        .filter(|r| applies(r, scan, Some(series_s), &player))
        .filter_map(|r| match r.then {
            Then::Warn(text) => Some(text),
            _ => None,
        })
        .collect()
}

/// The `LARP_` names a rule can give (switches and the settings' variables): the ones of the
/// launcher's own environment it passes on, as the player's.
pub fn rule_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = RULES
        .iter()
        .filter_map(|r| match r.then {
            Then::Switch(name, _) => Some(name),
            Then::Setting(key, _) => setting_env(key),
            _ => None,
        })
        .collect();
    // (A gate is the player's too: read from the environment as a rule's switch is.)
    names.push(GATE_12GB);
    names.push(GATE_16GB);
    names.sort_unstable();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pcscan::{AMD, Gpu, Power};

    fn pc(name: &str, vendor: u32, mb: u64) -> Scan {
        Scan {
            card: Some(Gpu { name: name.into(), vendor, own_mb: mb, ..Gpu::default() }),
            ram_mb: 32 * 1024,
            ..Scan::default()
        }
    }

    fn laptop_5050() -> Scan {
        pc("NVIDIA GeForce RTX 5050 Laptop GPU", NVIDIA, 7910)
    }

    #[test]
    fn async_compute_goes_off_where_the_processor_ends_the_frame() {
        let has_set = |d: &Decision, k: &str, v: &str| d.switches.iter().any(|s| *s == (k, v));
        let mut s = laptop_5050();
        for (logical, off) in [(20, true), (24, false), (0, false)] {
            s.topology = Some(crate::pcscan::Topology { logical, ..Default::default() });
            assert_eq!(has_set(&decide(&s, true, &Player::default()), "LARP_ASYNC_COMPUTE", "0"), off, "{logical}");
        }
        // On a desktop only a strong card gives it up, and only beside few processors.
        for (card, mb, logical, off) in [
            ("NVIDIA GeForce RTX 5080", 16_303, 8, true),
            ("NVIDIA GeForce RTX 4070 Ti SUPER", 16_376, 8, true),
            ("NVIDIA GeForce RTX 5080", 16_303, 12, false),
            ("NVIDIA GeForce RTX 5080", 16_303, 0, false),
            ("NVIDIA GeForce RTX 4070 SUPER", 12_282, 8, false),
            ("NVIDIA GeForce RTX 3060", 12_288, 8, false),
        ] {
            let mut desktop = pc(card, NVIDIA, mb);
            desktop.topology = Some(crate::pcscan::Topology { logical, ..Default::default() });
            assert_eq!(has_set(&decide(&desktop, true, &Player::default()), "LARP_ASYNC_COMPUTE", "0"), off, "{card}, {logical}");
        }
    }

    #[test]
    fn the_index_data_step_goes_on_for_strong_desktops_only() {
        let on = |s: &Scan, p: &Player| decide(s, false, p).switches.contains(&("LARP_MESHVS_INDEXED", "2"));
        for (card, vendor, mb, logical, want) in [
            ("NVIDIA GeForce RTX 5080", NVIDIA, 16_303, 16, true),
            ("NVIDIA GeForce RTX 4080 SUPER", NVIDIA, 16_376, 12, true),
            ("NVIDIA GeForce RTX 4070 Ti", NVIDIA, 12_282, 12, false),
            ("NVIDIA GeForce RTX 4070 Ti SUPER", NVIDIA, 16_376, 16, false),
            ("NVIDIA GeForce RTX 5080", NVIDIA, 16_303, 8, false),
            ("NVIDIA GeForce RTX 5080", NVIDIA, 16_303, 0, false),
            ("NVIDIA GeForce RTX 5080 Laptop GPU", NVIDIA, 16_303, 24, false),
            ("NVIDIA GeForce RTX 4070 SUPER", NVIDIA, 12_282, 16, false),
            ("AMD Radeon RX 9070 XT", AMD, 16_304, 16, false),
        ] {
            let mut s = pc(card, vendor, mb);
            assert!(!on(&s, &Player::default()), "{card}: processors not read");
            s.topology = Some(crate::pcscan::Topology { logical, ..Default::default() });
            assert_eq!(on(&s, &Player::default()), want, "{card}, {logical}");
            // The player's own value stays.
            let mut p = Player::default();
            p.add("LARP_MESHVS_INDEXED", "0", "options.ini");
            assert!(!on(&s, &p), "{card}, {logical}");
        }
    }

    fn has(d: &Decision, needle: &str) -> bool {
        d.lines.iter().any(|l| l.contains(needle))
    }

    #[test]
    fn every_rule_has_a_reason_and_a_source() {
        for r in RULES {
            assert!(!r.why.trim().is_empty() && !r.source.trim().is_empty(), "{}", r.id);
            assert!(RULES.iter().filter(|o| o.id == r.id).count() == 1, "{} twice", r.id);
            // The suggestion is made before the console is known.
            if r.then == Then::SuggestSeriesS {
                assert!(!r.when.iter().any(|c| matches!(c, If::SeriesS | If::SeriesX)), "{}", r.id);
            }
            // A setting a rule gives is one of the game's, with a value it takes.
            if let Then::Setting(key, value) = r.then {
                let s = larp_game::settings::SETTINGS.iter().find(|s| s.key == key).expect(key);
                let n: f64 = value.parse().expect(value);
                assert!(s.choices.iter().any(|c| (c.value - n).abs() < 1e-4), "{key}={value}");
                assert!(!s.target.in_block(), "{key}: LARP_AUTO_SETTINGS takes the layer's own options only");
            }
        }
    }

    /// NVIDIA Reflex 2 Frame Warp is the player's own choice: no rule turns it on (it needs
    /// NVIDIA's library, which Mangrove never ships).
    #[test]
    fn no_rule_gives_frame_warp() {
        for r in RULES {
            assert!(!matches!(r.then, Then::Setting("frame_warp", _) | Then::Switch("LARP_FRAME_WARP", _)), "{}", r.id);
        }
        assert!(!rule_names().contains(&"LARP_FRAME_WARP"));
    }

    #[test]
    fn gtx_cards_get_software_ray_tracing_that_misses() {
        let has_set = |d: &Decision, k: &str, v: &str| d.switches.iter().any(|s| *s == (k, v));
        let gtx = decide(&pc("NVIDIA GeForce GTX 1660 Ti", NVIDIA, 5966), true, &Player::default());
        assert!(has_set(&gtx, "LARP_SOFT_RT", "1") && has_set(&gtx, "LARP_SOFT_RT_MISS", "1"));
        let rtx = decide(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), true, &Player::default());
        assert!(!rtx.switches.iter().any(|s| s.0 == "LARP_SOFT_RT" || s.0 == "LARP_SOFT_RT_MISS"));
    }

    #[test]
    fn small_cards_are_suggested_series_s() {
        assert!(suggest(&laptop_5050()).0);
        assert!(suggest(&pc("NVIDIA GeForce RTX 3070 Laptop GPU", NVIDIA, 8192)).0);
        assert!(!suggest(&pc("NVIDIA GeForce RTX 4070 Ti", NVIDIA, 12_282)).0);
        assert!(!suggest(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303)).0);
        // A card not read: no suggestion.
        assert!(!suggest(&Scan::default()).0);
    }

    #[test]
    fn texture_detail_follows_the_card_and_the_console() {
        let player = Player::default();
        let at = |scan: &Scan, s: bool| {
            let mut v = decide(scan, s, &player).settings;
            v.retain(|(k, _)| *k == "texture_detail");
            v
        };
        assert_eq!(at(&laptop_5050(), true), vec![("texture_detail", "1")]);
        assert_eq!(at(&laptop_5050(), false), vec![("texture_detail", "2")]);
        assert_eq!(at(&pc("small", NVIDIA, 6144), true), vec![("texture_detail", "2")]);
        assert_eq!(at(&pc("NVIDIA GeForce RTX 4070 Ti", NVIDIA, 12_282), false), vec![("texture_detail", "1")]);
        assert!(at(&pc("NVIDIA GeForce RTX 4070 Ti", NVIDIA, 12_282), true).is_empty());
        assert!(at(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), false).is_empty());
        let d = decide(&laptop_5050(), true, &player);
        assert_eq!(d.auto_settings().as_deref(), Some("texture_detail=1"));
        assert!(has(&d, "auto: texture_detail=1 level down"));
        assert!(decide(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), false, &player).auto_settings().is_none());
    }

    #[test]
    fn nothing_above_the_console_on_any_card() {
        let player = Player::default();
        let has_set = |d: &Decision, k: &str, v: &str| d.settings.contains(&(k, v)) || d.switches.iter().any(|s| *s == (k, v));
        let d8 = decide(&laptop_5050(), true, &player);
        // No sharpening on any card (12-15, U5): the console sharpens nothing.
        assert!(!d8.settings.iter().any(|s| s.0 == "upscaler_sharpening"));
        assert!(has(&d8, "auto: no rule for sharpening after the upscaler (upscaler_sharpening): off on every card"));
        for (mb, s) in [(8_188, true), (10_240, true), (10_240, false), (12_282, true), (16_303, true), (16_303, false)] {
            let d = decide(&pc("NVIDIA GeForce RTX 4070 Ti", NVIDIA, mb), s, &player);
            assert!(!d.settings.iter().any(|s| s.0 == "upscaler_mode" || s.0 == "upscaler_sharpening"), "{mb}");
            assert!(!d.switches.iter().any(|w| w.0 == "LARP_S_WATER" || w.0 == "LARP_X_LOOK"), "{mb} {s}");
            assert!(!has_set(&d, "LARP_X_LOOK", "all"));
        }
        // The player's own render size or sharpening wins.
        let mut mine = Player::default();
        mine.add("upscaler_mode", "performance", "settings.ini");
        mine.add("LARP_SHARPENING", "0", "options.ini switches");
        let d = decide(&pc("NVIDIA GeForce RTX 3080", NVIDIA, 10_240), true, &mine);
        assert!(!d.settings.iter().any(|s| s.0 == "upscaler_mode" || s.0 == "upscaler_sharpening"));
        // Light mode on (settings.ini, or the launcher's question): its own render size stays.
        for (name, from) in [("light_mode", "settings.ini"), ("LARP_LIGHT", "options.ini switches")] {
            let mut light = Player::default();
            light.add(name, if name == "light_mode" { "on" } else { "1" }, from);
            let d = decide(&pc("NVIDIA GeForce RTX 3080", NVIDIA, 10_240), true, &light);
            assert!(!d.settings.iter().any(|s| s.0 == "upscaler_mode"), "{name}");
            assert!(!d.settings.iter().any(|s| s.0 == "upscaler_sharpening"), "{name}");
        }
        // The title's own texture bias, as the console samples it, on every card (12-15, U1): the
        // +1 correction is no card's default, and the reason is in the log.
        for (scan, s) in [(laptop_5050(), true), (pc("NVIDIA GeForce RTX 3080", NVIDIA, 10_240), false), (pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), true), (Scan::default(), true)] {
            let d = decide(&scan, s, &player);
            assert!(has_set(&d, "LARP_MIP_SECOND_FIX", "0") && !has_set(&d, "LARP_MIP_SECOND_FIX", "1"), "{:?}", d.switches);
            assert!(has(&d, "auto: LARP_MIP_SECOND_FIX=0 because the textures are sampled with the title's own upscaler bias"));
        }
        // The player's own correction still wins.
        let mut fix = Player::default();
        fix.add("LARP_MIP_SECOND_FIX", "1", "options.ini switches");
        assert!(!has_set(&decide(&laptop_5050(), true, &fix), "LARP_MIP_SECOND_FIX", "0"));
    }

    #[test]
    fn rtx_5050_gets_the_small_margin() {
        let has_set = |d: &Decision, k: &str, v: &str| d.switches.iter().any(|s| *s == (k, v));
        assert!(has_set(&decide(&laptop_5050(), true, &Player::default()), "LARP_CARD_MARGIN_MB", "128"));
        let other = decide(&pc("NVIDIA GeForce RTX 3080", NVIDIA, 10_240), true, &Player::default());
        assert!(!other.switches.iter().any(|s| s.0 == "LARP_CARD_MARGIN_MB"));
        let mut mine = Player::default();
        mine.add("LARP_CARD_MARGIN_MB", "400", "options.ini switches");
        assert!(!has_set(&decide(&laptop_5050(), true, &mine), "LARP_CARD_MARGIN_MB", "128"));
        assert!(has_set(&decide(&laptop_5050(), true, &Player::default()), "LARP_GIVE_BACK", "1"));
        assert!(!other.switches.iter().any(|s| s.0 == "LARP_GIVE_BACK"));
    }

    #[test]
    fn wires_are_drawn_whole_under_plain_dlss_only() {
        let wires = |player: &Player, scan: &Scan| decide(scan, true, player).switches.contains(&("LARP_WIRES_SOLID", "3"));
        assert!(wires(&Player::default(), &laptop_5050()));
        assert!(!wires(&Player::default(), &pc("NVIDIA GeForce GTX 1660 Ti", NVIDIA, 6_144)));
        for (name, value, whole) in [
            ("upscaler", "dlss", true),
            ("upscaler", "dlss rr", false),
            ("upscaler", "fsr", false),
            ("LARP_UPSCALER", "off", false),
            ("LARP_DLSS_RR", "1", false),
            ("LARP_WIRES_SOLID", "0", false),
        ] {
            let mut player = Player::default();
            player.add(name, value, "options.ini switches");
            assert_eq!(wires(&player, &laptop_5050()), whole, "{name}={value}");
        }
    }

    #[test]
    fn every_pc_gets_the_standing_switches() {
        let d = decide(&Scan::default(), false, &Player::default());
        assert_eq!(
            d.switches,
            vec![("LARP_D3D12_DRED", "faults"), ("LARP_SECTION_MB", "2"), ("LARP_STALL_MS", "70"), ("LARP_FRAME_LOAD", "1"), ("LARP_MIP_SECOND_FIX", "0")]
        );
        assert!(has(&d, "auto: LARP_D3D12_DRED=faults because"));
    }

    #[test]
    fn the_player_wins() {
        // settings.ini's texture_detail, options.ini's `full`, a switch of the player's.
        for (name, value, from) in [
            ("texture_detail", "full", "settings.ini"),
            ("texture_detail", "full", "options.ini"),
            ("LARP_TEXTURE_DETAIL", "0", "options.ini switches"),
        ] {
            let mut player = Player::default();
            player.add(name, value, from);
            let d = decide(&laptop_5050(), true, &player);
            assert!(!d.settings.iter().any(|s| s.0 == "texture_detail"), "{from}");
            assert!(has(&d, &format!("auto: texture_detail left to the player: {from} has {name}={value}")), "{:?}", d.lines);
        }
        let mut player = Player::default();
        player.add("LARP_D3D12_DRED", "1", "the environment");
        let d = decide(&Scan::default(), false, &player);
        assert_eq!(d.switches, vec![("LARP_SECTION_MB", "2"), ("LARP_STALL_MS", "70"), ("LARP_FRAME_LOAD", "1"), ("LARP_MIP_SECOND_FIX", "0")]);
        assert!(has(&d, "auto: LARP_D3D12_DRED left to the player: the environment has LARP_D3D12_DRED=1"));
    }

    #[test]
    fn settings_ini_is_read() {
        let mut p = Player::default();
        p.read_settings(b"; comment\n[picture]\nframe_generation = 2x ; on\ntexture_detail = default\nreflex=on\n");
        assert_eq!(p.given.len(), 2);
        assert_eq!(p.find("frame_generation").map(|g| g.1.as_str()), Some("2x"));
        assert!(p.find("texture_detail").is_none());
        let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain("frame_generation = 4x\r\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        let mut q = Player::default();
        q.read_settings(&utf16);
        assert_eq!(q.find("frame_generation").map(|g| g.1.as_str()), Some("4x"));
    }

    #[test]
    fn low_settings_are_the_players_choice_and_normal_stays_the_default() {
        // Normal (nothing chosen): today's settings on the 5050 laptop, with a suggestion only.
        let d = decide(&laptop_5050(), true, &Player::default());
        assert!(!d.switches.iter().any(|s| s.0 == "LARP_LOW_LOOK"), "{:?}", d.switches);
        assert!(!d.settings.iter().any(|s| s.0 == "render_scale_floor" || s.0 == "dlss_model"), "{:?}", d.settings);
        assert!(has(&d, "auto: warning: a laptop card of 8 GB"));
        // Low settings chosen in the launcher (an options.ini switch): the half size and DLSS K come with it.
        let mut low = Player::default();
        low.add("LARP_LOW_LOOK", "1", "options.ini switches");
        let l = decide(&laptop_5050(), true, &low);
        assert!(l.settings.iter().any(|s| s.0 == "render_scale_floor" && s.1 == "0"), "{:?}", l.settings);
        assert!(l.settings.iter().any(|s| s.0 == "dlss_model" && s.1 == "11"));
        assert!(!has(&l, "auto: warning: a laptop card of 8 GB"));
        // A desktop card is not told; a player who chose it there still gets it.
        assert!(!has(&decide(&pc("NVIDIA GeForce RTX 4060", NVIDIA, 8_188), true, &Player::default()), "laptop card of 8 GB"));
        assert!(decide(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), false, &low).settings.iter().any(|s| s.0 == "dlss_model"));
        // The player's own floor wins over the low settings' one.
        let mut own = low;
        own.read_settings(b"render_scale_floor = balanced\n");
        assert!(!decide(&laptop_5050(), true, &own).settings.iter().any(|s| s.0 == "render_scale_floor"));
    }

    /// Light mode on an 8 GB card keeps the console's render size; the player's own floor wins.
    #[test]
    fn light_mode_on_a_small_card_keeps_the_consoles_size() {
        let floor = |d: &Decision| d.settings.contains(&("render_scale_floor", "0"));
        for (name, value) in [("light_mode", "on"), ("LARP_LIGHT", "1")] {
            let mut light = Player::default();
            light.add(name, value, "options.ini");
            assert!(floor(&decide(&laptop_5050(), true, &light)), "{name}");
            assert!(!floor(&decide(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), false, &light)), "{name}");
            light.add("render_scale_floor", "balanced", "settings.ini");
            assert!(!floor(&decide(&laptop_5050(), true, &light)), "{name}");
        }
        assert!(!floor(&decide(&laptop_5050(), true, &Player::default())));
    }

    #[test]
    fn frame_generation_warnings() {
        let mut fg2 = Player::default();
        fg2.read_settings(b"frame_generation = 2x\n");
        let mut fg4 = Player::default();
        fg4.read_settings(b"frame_generation = 4x\n");
        // An 8 GB card with frame generation in settings.ini: a warning, the player's choice kept
        // (12-12); a 16 GB card says nothing.
        let d = decide(&laptop_5050(), true, &fg2);
        assert!(!d.switches.iter().any(|s| s.0 == "LARP_FRAME_GENERATION"), "{:?}", d.switches);
        assert!(has(&d, "auto: warning: frame generation on a card under 10 GB"));
        assert!(!d.settings.iter().any(|s| s.0 == "frame_generation"));
        assert!(!has(&decide(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), false, &fg2), "card under 10 GB"));
        let big = decide(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), false, &fg2);
        assert!(!big.switches.iter().any(|s| s.0 == "LARP_FRAME_GENERATION"));
        // 4x: an RTX 50 may, an RTX 40 and another vendor's card may not; an unknown name says nothing.
        assert!(!has(&decide(&pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303), false, &fg4), "needs an RTX 50"));
        assert!(has(&decide(&pc("NVIDIA GeForce RTX 4070 SUPER", NVIDIA, 12_282), false, &fg4), "needs an RTX 50"));
        assert!(has(&decide(&pc("AMD Radeon RX 7800 XT", AMD, 16_368), false, &fg4), "needs an RTX 50"));
        assert!(has(&decide(&pc("NVIDIA GeForce GTX 1080 Ti", NVIDIA, 11_264), false, &fg4), "needs an RTX 50"));
        assert!(!has(&decide(&pc("NVIDIA RTX A4000", NVIDIA, 16_376), false, &fg4), "needs an RTX 50"));
        assert!(!has(&decide(&pc("NVIDIA GeForce RTX 4070 SUPER", NVIDIA, 12_282), false, &fg2), "needs an RTX 50"));
        // From another place than settings.ini (a switch), the rule does not read it.
        let mut sw = Player::default();
        sw.add("frame_generation", "4x", "options.ini switches");
        assert!(!has(&decide(&pc("NVIDIA GeForce RTX 4070 SUPER", NVIDIA, 12_282), false, &sw), "needs an RTX 50"));
    }

    /// The 12 GB class's rules: nothing without their gate, the switch and the warning with it,
    /// the player's own values kept, and no other card class touched.
    #[test]
    fn the_12gb_rules_wait_for_their_gate_and_leave_the_players_choice() {
        let ti = pc("NVIDIA GeForce RTX 4070 Ti", NVIDIA, 12_282);
        let has_set = |d: &Decision, k: &str, v: &str| d.switches.iter().any(|s| s.0 == k && s.1 == v);
        let mut fg = Player::default();
        fg.read_settings(b"frame_generation = 2x\n");
        // Without the gate: as before.
        let d = decide(&ti, false, &fg);
        assert!(!has_set(&d, "LARP_PRESSURE_IDLE", "1"));
        assert!(!has(&d, "card of 12.5 GB or less"));
        // With it: the switch, and the warning with the player's frame generation kept.
        let mut gated = fg.clone();
        gated.add(GATE_12GB, "1", "the environment");
        let d = decide(&ti, false, &gated);
        assert!(has_set(&d, "LARP_PRESSURE_IDLE", "1"));
        assert!(has(&d, "auto: LARP_PRESSURE_IDLE=1 because"));
        assert!(has_set(&d, "LARP_SMALL_HOLD", "1"));
        assert!(!has_set(&decide(&ti, false, &fg), "LARP_SMALL_HOLD", "1"), "the hold waits for the gate");
        // The three heap switches: on without the gate too, off with LARP_AUTO_12GB=0.
        let mut off = fg.clone();
        off.add(GATE_12GB, "0", "options.ini switches");
        for (k, v) in [("LARP_HEAP_LANES", "1"), ("LARP_TILE_COMPACT", "1"), ("LARP_TEXHEAP_COMPACT_NEAR", "1")] {
            assert!(has_set(&d, k, v), "{k}");
            assert!(has_set(&decide(&ti, false, &fg), k, v), "{k} without the gate");
            assert!(!has_set(&decide(&ti, false, &off), k, v), "{k} with the gate at 0");
        }
        assert!(has(&d, "auto: warning: frame generation as an Xbox Series X on a card of 12.5 GB or less"));
        assert!(!d.switches.iter().any(|s| s.0 == "LARP_FRAME_GENERATION"));
        assert!(!d.settings.iter().any(|s| s.0 == "frame_generation"));
        // No frame generation in settings.ini, or the Series S: no warning.
        let mut gate_only = Player::default();
        gate_only.add(GATE_12GB, "1", "options.ini switches");
        assert!(!has(&decide(&ti, false, &gate_only), "card of 12.5 GB or less"));
        assert!(!has(&decide(&ti, true, &gated), "card of 12.5 GB or less"));
        assert!(has_set(&decide(&ti, true, &gated), "LARP_PRESSURE_IDLE", "1"));
        // The player's own switch wins.
        let mut own = gated.clone();
        own.add("LARP_PRESSURE_IDLE", "0", "options.ini switches");
        let d = decide(&ti, false, &own);
        assert!(!d.switches.iter().any(|s| s.0 == "LARP_PRESSURE_IDLE"));
        assert!(has(&d, "auto: LARP_PRESSURE_IDLE left to the player"));
        // Other classes: an 8 GB card has give-back mode and its own warning, a 16 GB one the room.
        for other in [laptop_5050(), pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303)] {
            let d = decide(&other, false, &gated);
            assert!(!has_set(&d, "LARP_PRESSURE_IDLE", "1"));
            assert!(!has(&d, "card of 12.5 GB or less"));
        }
    }

    /// The 16 GB class's rules: the three switches unless their gate is 0, no hold or idle step, and
    /// neither gate reaches the other class.
    #[test]
    fn the_16gb_rules_are_on_unless_their_own_gate_is_0() {
        let big = pc("NVIDIA GeForce RTX 5080", NVIDIA, 16_303);
        let ti = pc("NVIDIA GeForce RTX 4070 Ti", NVIDIA, 12_282);
        let has_set = |d: &Decision, k: &str| d.switches.iter().any(|s| s.0 == k && s.1 == "1");
        let three = ["LARP_HEAP_LANES", "LARP_TILE_COMPACT", "LARP_TEXHEAP_COMPACT_NEAR"];
        let mut g16 = Player::default();
        g16.add(GATE_16GB, "1", "options.ini switches");
        let mut off16 = Player::default();
        off16.add(GATE_16GB, "0", "options.ini switches");
        let mut off12 = Player::default();
        off12.add(GATE_12GB, "0", "options.ini switches");
        let d = decide(&big, false, &g16);
        for k in three {
            assert!(has_set(&d, k), "{k}");
            assert!(has_set(&decide(&big, false, &Player::default()), k), "{k} without the gate");
            assert!(!has_set(&decide(&big, false, &off16), k), "{k} with the 16 GB gate at 0");
            assert!(has_set(&decide(&big, false, &off12), k), "{k}: the 12 GB gate at 0 leaves a 16 GB card");
            assert!(has_set(&decide(&ti, false, &off16), k), "{k}: the 16 GB gate at 0 leaves a 12 GB card");
        }
        assert!(!has_set(&d, "LARP_SMALL_HOLD"));
        assert!(!has_set(&d, "LARP_PRESSURE_IDLE"));
        // The player's own switch wins.
        let mut own = g16.clone();
        own.add("LARP_TILE_COMPACT", "0", "options.ini switches");
        let d = decide(&big, false, &own);
        assert!(!d.switches.iter().any(|s| s.0 == "LARP_TILE_COMPACT"));
        assert!(has_set(&d, "LARP_HEAP_LANES"));
    }

    /// The 8 GB class's two heap switches: on as either console, the player's own value first, and a
    /// card not read or of 10 GB keeps the build's own.
    #[test]
    fn an_8gb_card_gives_its_part_filled_heaps_back() {
        let none = Player::default();
        let set = |d: &Decision, k: &str| d.switches.iter().find(|s| s.0 == k).map(|s| s.1);
        for k in ["LARP_HEAP_LANES", "LARP_TILE_COMPACT"] {
            for s in [true, false] {
                assert_eq!(set(&decide(&laptop_5050(), s, &none), k), Some("1"), "{k}");
                assert_eq!(set(&decide(&pc("NVIDIA GeForce RTX 3080", NVIDIA, 10_240), s, &none), k), None, "{k} at 10 GB");
            }
            assert_eq!(set(&decide(&Scan::default(), true, &none), k), None, "{k} with no card read");
            let mut own = Player::default();
            own.add(k, "0", "options.ini switches");
            assert_eq!(set(&decide(&laptop_5050(), true, &own), k), None, "{k} left to the player");
        }
    }

    #[test]
    fn console_battery_and_memory_warnings() {
        let none = Player::default();
        assert!(has(&decide(&laptop_5050(), false, &none), "auto: warning: Xbox Series X on a card of 8.5 GB"));
        assert!(!has(&decide(&laptop_5050(), true, &none), "Xbox Series X on a card"));
        let mut s = laptop_5050();
        assert!(!has(&decide(&s, true, &none), "on battery"));
        s.power = Some(Power { battery: true, on_mains: Some(false), percent: Some(40) });
        assert!(has(&decide(&s, true, &none), "auto: warning: on battery power"));
        s.power = Some(Power { battery: true, on_mains: Some(true), percent: Some(40) });
        assert!(!has(&decide(&s, true, &none), "on battery"));
        s.ram_mb = 16 * 1024 - 300;
        assert!(has(&decide(&s, true, &none), "less than 20 GB of RAM"));
        s.ram_mb = 0;
        assert!(!has(&decide(&s, true, &none), "of RAM"));
    }

    #[test]
    fn unknown_facts_are_said_and_left() {
        let d = decide(&Scan::default(), false, &Player::default());
        assert_eq!(d.lines.iter().filter(|l| l.starts_with("auto: no rule for ")).count(), NO_RULE.len());
        assert!(d.lines.iter().all(|l| l.starts_with("auto: ")));
    }

    #[test]
    fn rule_names_are_the_switches_and_the_settings_variables() {
        assert_eq!(rule_names(), vec![
                "LARP_ASYNC_COMPUTE",
                "LARP_AUTO_12GB",
                "LARP_AUTO_16GB",
                "LARP_CARD_MARGIN_MB",
                "LARP_D3D12_DRED",
                "LARP_DLSS_PRESET",
                "LARP_FRAME_LOAD",
                "LARP_GIVE_BACK",
                "LARP_HEAP_LANES",
                "LARP_MESHVS_INDEXED",
                "LARP_MIP_SECOND_FIX",
                "LARP_PRESSURE_IDLE",
                "LARP_RENDER_FLOOR",
                "LARP_RT_POSITIONS",
                "LARP_SECTION_MB",
                "LARP_SMALL_HOLD",
                "LARP_SOFT_RT",
                "LARP_SOFT_RT_MISS",
                "LARP_STALL_MS",
                "LARP_TEXHEAP_COMPACT_NEAR",
                "LARP_TEXTURE_DETAIL",
                "LARP_TILE_COMPACT",
                "LARP_WIRES_SOLID"
            ]);
    }
}
