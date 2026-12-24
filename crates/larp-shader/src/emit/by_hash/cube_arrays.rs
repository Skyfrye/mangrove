// The entries of by_hash::CUBE_ARRAYS: the program, and the byte offset of its sample of a cube
// array (console 2D array dimension on a cube array view; third coordinate the face plus 8 times
// the slice). The six light programs from skuza-oss/vodka 599d6c4 (PandaChanMan, larp #1221); the
// last three found 12-20 by the corpus scan (by_hash::cube_scan::image_sites against each
// container's PSV0 kinds): with them every image read of a declared TextureCubeArray is listed,
// and no other declared kind is read as another.
&[
    // PSPointLight, PSCapsuleLight: on surfaces
    (0x55e5_2a40_b5d7_9b20, 0x1600),
    (0xa885_ba5d_98ce_46bf, 0x1720),
    // PSPointLightAtmosphericVolumetric, PSCapsuleLightAtmosphericVolumetric: in mist
    (0x5d43_8990_2b7a_1230, 0x1844),
    (0x84d6_9062_8d0f_4d29, 0x195c),
    // PSPointLightUnderwaterVolumetric, PSCapsuleLightUnderwaterVolumetric
    (0x3418_d12b_aef0_2f3c, 0x08cc),
    (0x9ef4_880c_6edb_2123, 0x0adc),
    // PS_GenerateCube: an ambient cube from a probe slice at level 6 (`image_sample_l`)
    (0xa728_ac49_8507_5dac, 0x0198),
    // PS_BlitCube, PS_BlitCubeViewport: slice 0 of a cube array copied face by face
    (0x025b_a569_57dd_b59c, 0x00a4),
    (0x5796_e2f2_0004_e805, 0x00a4),
]
