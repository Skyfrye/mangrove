//! The Radeon (AMD) measures, on when the host adapter is AMD's (vendor 0x1002): one line at
//! the start says which are on, for a tester's log. Port of vodka ad61e45 (Radeon support, from
//! vodka-rdna and larp-amd), GPL-3.0. Every measure is gated on `larp_shader::emit::host_is_amd`,
//! so other hosts run and translate as before.

/// Says, once the host device is made, which AMD measures are on (`device`: its PCI device id).
pub(crate) fn say_measures(device: u32, rdna2: bool) {
    let glass = if crate::pipeline::glass_prepass_left_out() { "left out" } else { "made" };
    tracing::info!(
        device = format_args!("{device:#06x}"),
        rdna2,
        compiler_guard = crate::pipeline::compiler_guard::enabled(),
        pipeline_workers_at_most = 8,
        portable_view_heap = std::env::var("LARP_UNCAPPED_VIEWS").ok().as_deref().map(str::trim) != Some("1"),
        glass_prepass = glass,
        drop_unbuilt_rt = crate::rt::drop_unbuilt(),
        heap_index_first_lane = larp_shader::emit::heap_first_lane_enabled(),
        killed_pixels_leave_at_once = larp_shader::emit::no_live_quads_enabled(),
        "host device: AMD card, its workarounds are on (LARP_COMPILER_GUARD, LARP_UNCAPPED_VIEWS, \
         LARP_AMD_GLASS_PREPASS, LARP_DROP_UNBUILT_RT, LARP_HEAP_FIRST_LANE, LARP_NO_LIVE_QUADS: 0/1 to change one)"
    );
}
