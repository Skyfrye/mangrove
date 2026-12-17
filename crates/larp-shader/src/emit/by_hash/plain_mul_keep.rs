// The entries of y_hash::PLAIN_MUL_KEEP: data only, read by the code there; not part of
// the translator's identity (crate::sources): each program's cache key takes what applies
// to it (crate::emit::rules_for), and only with the switch on.
//
// Genuine temporal-history accumulators, persistent irradiance/probe caches, exposure/luma/
// bloom, sky/cloud caches, simulations, feedback and 3D LUT programs from the 1,000 heaviest
// programs (2026-12-16): kept guarded under =1 and =2/	rim; enabled only under
// LARP_SHADER_PLAIN_MUL=3 (or ll) for ceiling comparison. Sorted.
&[
    0x00fa_e014_69d3_945d, // ps PS_CalculateExposure_396dfccc
    0x052a_2316_a03b_9ba1, // cs CS_LUT3DBakeColorGradingAdjustments_39a5dbbe
    0x0560_ac64_6b35_8460, // cs CS_LUT3DIdentity_18712f35
    0x058b_0f63_79a8_e312, // cs CS_ComputeFeedbackList_cd8aa16e
    0x0908_c3a8_5098_c08c, // cs CS_CloudDensityField_3821bb39
    0x0a5d_4f90_47b3_dce4, // cs CS_IrradianceCache_IntegrateIrradianceSH_cb05754f
    0x1426_4103_296a_a43a, // cs CS_Primary_RegisterAllocationRequests_98f31ccb
    0x1782_9ac7_1aab_4e8d, // cs CS_RTDistantShadowTraceTemporalUpsample4X32_Tiled_d6296256
    0x19e2_15b4_7ff9_112a, // cs CS_ClearFeedbackSetup_cd8aa16e
    0x214c_ae4f_6e1e_f745, // cs ComputeSceneHistogramDepthWeightedCS_208f4a8f
    0x26b8_bbb2_e7ae_4dc6, // cs CS_SkyView_0c93c234
    0x29cb_081b_31c4_db70, // cs CS_IrradianceCache_Schedule_ad0ae265
    0x2c35_92e9_bbad_543f, // cs CS_AlphaTransmissionHistoryResolve_852f50a1
    0x321c_c098_721d_9ca3, // cs CS_Primary_Schedule_8be0ea19
    0x348e_1e8c_414c_7eca, // cs CS_SkyMain_1d0e398e
    0x3499_2f2b_65a7_89a5, // cs CS_TemporalResolve1_Alpha_68979fba
    0x34fb_51b8_a031_2e82, // cs CS_ScreenProbes_TemporalResolve_ReflectiveCaustics_a911b49c
    0x3a3c_2b3f_2364_d207, // cs CS_IrradianceCache_ConsumeProbeShadingSignal_24cafd88
    0x3ead_96ab_96fd_6411, // cs CS_IrradianceCache_GenerateArgs_dd7b4baa
    0x497f_59fd_986a_aebb, // cs CS_LUT3DBlend4WithTonalAdjustments_18712f35
    0x4fcf_2601_5f70_eecf, // cs CS_IrradianceCache_UpdateActivation_75e10e5a
    0x5451_38fd_b1d9_4e1b, // cs CS_MultipleScattering_33462e9b
    0x5460_ce5f_3b92_5eee, // ps PS_UpSampleBloomFilterBlend_6504420a
    0x5e43_6c09_d90e_d218, // cs LuminanceMinMaxDownsampleInitCS_1813527e
    0x5ed7_7e9e_8f08_4dea, // cs CS_Primary_PrefilterAndIntegrateIrradianceSH_0026badd
    0x5ff1_c28e_b259_04c0, // cs CS_IrradianceCache_UpdateVirtualTable_f1ac830c
    0x6200_a2bc_2cf0_e9e8, // cs CS_IrradianceCache_ClearShadingChangeSignals_2cb5fe55
    0x6608_1415_3af4_3185, // cs CS_UpdateParticles_cbe24474
    0x6800_ca45_31a4_15e8, // ps PS_AlbedoFreeLuminanceSourceDownsample_c99c6b25
    0x68c2_568a_d0d4_f2eb, // cs CS_Primary_ConsumeProbeShadingSignal_24cafd88
    0x6bb4_93a3_9685_ddcc, // cs CS_ScreenProbes_Inject_19876d57
    0x6fad_2980_c277_4c90, // cs CS_UpdateHistory_e877ef6e
    0x715d_a27a_0501_263f, // cs CS_Primary_UpdateVirtualTable_aa3c5065
    0x7188_3e40_620a_567a, // cs CS_TemporalResolve2_Opaque_FrameStatistics_357e0818
    0x78c0_4f8d_197a_2904, // cs CS_AmbientMapSkyClassified32_5f10d278
    0x78f5_4f95_839e_3adf, // cs CS_BloomDownsampleKarisTAAHistory_d9c717d8
    0x7ec3_2976_ba4a_1227, // cs CS_SkyRadianceCache_Camera_BlurAndApply_458ea59f
    0x7f0a_0286_3046_f2cf, // cs CS_SurfaceWaveSimFilterX_97b22f08
    0x84ca_b312_955c_0693, // cs CS_BloomDownsampleKarisWithOpticalMask_d9c717d8
    0x8751_a6c8_6d96_574a, // ps PS_UpdateFoam_d80f949e
    0x914a_3a6c_07cf_c8e3, // ps PS_LuminanceSourceDownsampleMRT_1470ffb6
    0x9229_8455_bb30_ed0e, // cs LuminanceMinMaxDownsampleFinalCS_1813527e
    0x93cb_d0fb_e56c_13e3, // cs CS_BloomDownsampleKaris_d9c717d8
    0x98bd_9f9a_e5f9_c7e3, // ps PS_DownSampleBloomFilterKaris_557ae3d7
    0x98fe_5b15_47cc_06de, // cs CS_Accumulate_VelXYZOnly_67d1476f
    0x9938_c251_a313_fe28, // cs CS_SkyRadianceCache_6349d88b
    0x9a33_a94e_2820_9a2f, // cs CS_TemporalResolve2_Water_357e0818
    0xa64f_464c_720e_baed, // cs CS_CloudMultiScatteringCache_TimeSliced_bc6ea203
    0xa7cf_e758_751c_20aa, // ps ps_sky_paraboloid_reflection_c3dfdbd9
    0xb2ef_a9e5_3e9a_a087, // cs CS_IrradianceCache_RegisterShadowTraceRequests_5788724f
    0xb585_9071_1766_1f1b, // cs ptfx_CS_LightModeData_Update_54e26b36
    0xb7de_1a80_5fbb_ac3c, // cs CS_AccumulateLocalLightInscatteringVolume_7e2f5eef
    0xbe54_fcb6_ed84_d9d6, // cs CS_UpdateDynamicFoam_aa2f6abb
    0xbf23_e945_a2c6_6115, // cs CS_SurfaceWaveSimFilterY_45974931
    0xbf59_ac28_a623_12e6, // cs CS_SkyRadianceCache_Camera_Reconstruct_54275330
    0xc7d7_a628_3fad_3cd6, // cs CS_RayBudgeting_Accumulate_17727a59
    0xc7fd_991b_910d_c7fe, // cs CS_TransmissionVolumetricsTemporal_Tiled_60c4612a
    0xc89f_7bd3_8af4_f529, // cs CS_SceneColorTemporalResolveDualOutputDOFAware_ecd3fb1f
    0xcf7a_9d32_8289_d2a8, // cs CS_SkyRadianceCache_Camera_Gather_8421f5b6
    0xd3e4_4e75_4b3e_b6aa, // cs CS_UpdatePosePosition_99f493c4
    0xd894_b34b_8007_0ea1, // cs CS_SurfaceWaveSimUpdate_d1cc4743
    0xda2f_dff4_709c_3189, // cs CS_Primary_ResetVirtualTable_1ba1bef2
    0xe07a_678d_3f79_d4cd, // cs CS_IrradianceCache_RegisterAllocationRequests_9e4846f6
    0xe622_b718_b6d9_b057, // cs ComputeAverageDepthWeightedLuminanceFromHistogramCS_b3fd0161
    0xe6d8_226a_6870_f577, // cs CS_CacheScreenSpaceRadiance_eed2fc35
    0xec40_c284_fa47_807f, // cs CS_Accumulate_2ccbe91f
    0xec45_28c0_14a9_96ca, // cs CS_ProcessFeedbackBuffer_bebe3377
    0xf51f_7e1b_e64e_6e9e, // ps PS_LuminanceSourceDownsample_388651a3
    0xf76d_0645_aef6_5f3a, // cs CS_LUT3DBlend4WithBaseLayer_46c2934c
    0xfc37_7576_bf88_0c30, // cs LuminanceMinMaxDownsampleCS_1813527e
    0xfd46_5200_3220_8bed, // cs CS_ComputeLuminanceBilateralGrid_fd055897
]
