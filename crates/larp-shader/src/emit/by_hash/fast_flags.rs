// The entries of `by_hash::FAST_FLAGS`: data only, read by the code there (which says what an
// entry means); not part of the translator's identity (`crate::sources`): each program's cache
// key takes what applies to it (`crate::emit::rules_for`), and only with the switch on.
//
// The 40 programs with the most card time in the translator study's two captures (flyover and
// dock, 2026-12-15), in that order; none of them runs as a hand replacement. Beside each: its
// kind and its card time in the two captures, in ms (profiler captures: good for shares).
&[
    // MS_VS_PropFoliageDeferred_7cf79608 (mesh; 1.16 / 0.14)
    0xadc5_c689_b055_2cc2,
    // PS_PropFoliageDeferredTo_GBuffer_490a951c (pixel; 0.91 / 0.14)
    0x64ea_0f34_28db_6a24,
    // VS_TiledLighting_fdbb4ddc (vertex; 0.62 / 0.76)
    0x25eb_c920_75b6_2822,
    // MSR_VS_TransformSkinD_DetailMapsOff_NoDeform_34f92402 (mesh; 0.53 / 0.05)
    0x0a2e_a81c_a59d_6510,
    // CS_Gather_Classified_2_255b235d (compute; 0.52 / 0.00)
    0x8bbc_bda6_008e_aa37,
    // PS_VehicleLiveryOffDetailMapsOffDeferred_NoDeform_34f92402 (pixel; 0.44 / 0.02)
    0x19ac_d330_dacc_8f32,
    // PS_PropFoliageDeferredTo_GBuffer_33e09f97 (pixel; 0.44 / 0.26)
    0x6539_386a_badf_88c7,
    // MSNC_VS_PropFoliageSkinDeferred_4352f5e1 (mesh; 0.44 / 0.26)
    0x89a6_2261_7919_c92a,
    // MS_VS_Transform_4dbafe93 (mesh; 0.44 / 0.01)
    0x7923_14ea_e4f7_da77,
    // PS_DeferredTextured_4dbafe93 (pixel; 0.44 / 0.01)
    0x7bde_fdfd_e461_f6e3,
    // CS_Gather_Classified_3_255b235d (compute; 0.36 / 0.00)
    0x915e_d81e_a580_a276,
    // PS_CascadeShadows_texture_a14f0f80 (pixel; 0.32 / 0.30)
    0x3084_ebdc_38f9_b9ec,
    // MSNC_VS_CascadeShadows_drawskinnedTexture_a14f0f80 (mesh; 0.32 / 0.30)
    0xff2a_fa5e_9a46_0ff0,
    // PS_DeferredTextured_c5fd36bb (pixel; 0.30 / 0.10)
    0x43e2_4028_d4a1_faef,
    // MS_VS_TransformD_c5fd36bb (mesh; 0.30 / 0.11)
    0xb7a8_1f5b_96f4_ca93,
    // PS_DeferredTextured_942fcba4 (pixel; 0.29 / 0.05)
    0x47ec_4323_5084_505f,
    // MS_VS_TransformD_c5fd36bb (mesh; 0.29 / 0.05)
    0x9037_76ba_469c_8bac,
    // CS_Gather_Classified_19_255b235d (compute; 0.28 / 0.27)
    0x87df_9971_1607_dd60,
    // PS_DeferredTexturedStdNC_48fb7423 (pixel; 0.27 / 0.01)
    0x43fc_2af1_f709_20f1,
    // MS_VS_TransformTerrainNormalTint_e74ae427 (mesh; 0.27 / 0.01)
    0xa6a6_702e_5c2a_8ba9,
    // PS_DeferredTextured_a9c57b97 (pixel; 0.27 / 0.21)
    0xb0e2_93b1_b8fa_5a77,
    // MSNC_VS_TransformSkinD_9e3a1555 (mesh; 0.27 / 0.21)
    0xfe66_0f2d_6d57_de76,
    // PS_DeferredTexturedStdNC_48fb7423 (pixel; 0.26 / 0.25)
    0xd9fc_b8a4_425f_c59b,
    // MS_VS_TransformTerrainNormalTint_e74ae427 (mesh; 0.26 / 0.25)
    0xdf4b_2c77_98c1_4c90,
    // PS_PropFoliageDeferredTo_GBuffer_490a951c (pixel; 0.26 / 0.00)
    0xd3bf_7d8d_c468_a3d7,
    // MS_VS_TransformD_8f670aab (mesh; 0.22 / 0.05)
    0x3a08_7a87_f2a2_ad3c,
    // PS_DeferredTextured_edc1bca3 (pixel; 0.22 / 0.05)
    0x8906_9e13_1eab_ee03,
    // TL_PS_PBR_MATERIAL_STANDARD_42ad1e50 (pixel; 0.21 / 0.41)
    0x1cd9_bc63_4417_a981,
    // TL_PS_NoDir_PBR_MATERIAL_STANDARD_42ad1e50 (pixel; 0.19 / 0.00)
    0x48e7_4d16_cbfa_45e3,
    // CS_ReconstructRaymarchClassifiedNoAlpha_2d384eab (compute; 0.19 / 0.00)
    0x982f_3ccc_d5c0_4294,
    // MSNC_VS_CascadeShadows_drawskinnedTexture_a14f0f80 (mesh; 0.18 / 0.16)
    0x9b33_0a4c_15bc_3e97,
    // PS_CompositeNMB_97148495 (pixel; 0.18 / 0.18)
    0x6318_f669_e4f1_7d65,
    // VS_PassthroughComposite_97148495 (vertex; 0.18 / 0.18)
    0x7aff_bd5b_baa8_30f3,
    // MST_DS_TerrainTransform_81e6aabb (mesh; 0.17 / 0.00)
    0x1fa9_5eef_5c15_717d,
    // CS_Gather_Classified_18_255b235d (compute; 0.16 / 0.58)
    0x776d_835d_a5ff_a646,
    // CS_TransmissionVolumetrics_Tiled_LocalLights_ff333313 (compute; 0.00 / 0.22)
    0x6f22_5b64_1c5b_0708,
    // CS_ShadowRenderTiledCascadesAlphaCB_9945271c (compute; 0.01 / 0.00)
    0x922e_1d0e_e1e1_9a85,
    // CS_ShadowRenderTiledCascadesCB_9945271c (compute; 0.08 / 0.00)
    0xbe6c_e5d8_49d5_1127,
    // CS_SceneColorTemporalResolveDualOutputDOFAware_ecd3fb1f (compute; 0.00 / 0.09)
    0xc89f_7bd3_8af4_f529,
    // MST_DS_TerrainTransform_81e6aabb (mesh; 0.00 / 0.30)
    0x56a8_4ca7_3fca_9a9c,
]
