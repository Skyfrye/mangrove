// The entries of `phase4::EXACT_HEAVY`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // The forty programs that took the most card time in the two profiler captures of the
    // translator study of 12-15 (a flyover and a dock stop; ms in each, relative), in that
    // order. The five foliage programs (mesh adc5c689 and 89a62261, pixel 64ea0f34, 6539386a
    // and d3bf7d8d) are among them.
    0xadc5c689b0552cc2, // mesh MS_VS_PropFoliageDeferred_7cf79608 (1.16 / 0.14)
    0x64ea0f3428db6a24, // pixel PS_PropFoliageDeferredTo_GBuffer_490a951c (0.91 / 0.14)
    0x25ebc92075b62822, // vertex VS_TiledLighting_fdbb4ddc (0.62 / 0.76)
    0x0a2ea81ca59d6510, // mesh MSR_VS_TransformSkinD_DetailMapsOff_NoDeform_34f92402 (0.53 / 0.05)
    0x8bbcbda6008eaa37, // compute CS_Gather_Classified_2_255b235d (0.52 / 0.00)
    0x19acd330dacc8f32, // pixel PS_VehicleLiveryOffDetailMapsOffDeferred_NoDeform_34f92402 (0.44 / 0.02)
    0x6539386abadf88c7, // pixel PS_PropFoliageDeferredTo_GBuffer_33e09f97 (0.44 / 0.26)
    0x89a622617919c92a, // mesh MSNC_VS_PropFoliageSkinDeferred_4352f5e1 (0.44 / 0.26)
    0x792314eae4f7da77, // mesh MS_VS_Transform_4dbafe93 (0.44 / 0.01)
    0x7bdefdfde461f6e3, // pixel PS_DeferredTextured_4dbafe93 (0.44 / 0.01)
    0x915ed81ea580a276, // compute CS_Gather_Classified_3_255b235d (0.36 / 0.00)
    0x3084ebdc38f9b9ec, // pixel PS_CascadeShadows_texture_a14f0f80 (0.32 / 0.30)
    0xff2afa5e9a460ff0, // mesh MSNC_VS_CascadeShadows_drawskinnedTexture_a14f0f80 (0.32 / 0.30)
    0x43e24028d4a1faef, // pixel PS_DeferredTextured_c5fd36bb (0.30 / 0.10)
    0xb7a81f5b96f4ca93, // mesh MS_VS_TransformD_c5fd36bb (0.30 / 0.11)
    0x47ec43235084505f, // pixel PS_DeferredTextured_942fcba4 (0.29 / 0.05)
    0x903776ba469c8bac, // mesh MS_VS_TransformD_c5fd36bb (0.29 / 0.05)
    0x87df99711607dd60, // compute CS_Gather_Classified_19_255b235d (0.28 / 0.27)
    0x43fc2af1f70920f1, // pixel PS_DeferredTexturedStdNC_48fb7423 (0.27 / 0.01)
    0xa6a6702e5c2a8ba9, // mesh MS_VS_TransformTerrainNormalTint_e74ae427 (0.27 / 0.01)
    0xb0e293b1b8fa5a77, // pixel PS_DeferredTextured_a9c57b97 (0.27 / 0.21)
    0xfe660f2d6d57de76, // mesh MSNC_VS_TransformSkinD_9e3a1555 (0.27 / 0.21)
    0xd9fcb8a4425fc59b, // pixel PS_DeferredTexturedStdNC_48fb7423 (0.26 / 0.25)
    0xdf4b2c7798c14c90, // mesh MS_VS_TransformTerrainNormalTint_e74ae427 (0.26 / 0.25)
    0xd3bf7d8dc468a3d7, // pixel PS_PropFoliageDeferredTo_GBuffer_490a951c (0.26 / 0.00)
    0x3a087a87f2a2ad3c, // mesh MS_VS_TransformD_8f670aab (0.22 / 0.05)
    0x89069e131eabee03, // pixel PS_DeferredTextured_edc1bca3 (0.22 / 0.05)
    0x1cd9bc634417a981, // pixel TL_PS_PBR_MATERIAL_STANDARD_42ad1e50 (0.21 / 0.41)
    0x48e74d16cbfa45e3, // pixel TL_PS_NoDir_PBR_MATERIAL_STANDARD_42ad1e50 (0.19 / 0.00)
    0x982f3cccd5c04294, // compute CS_ReconstructRaymarchClassifiedNoAlpha_2d384eab (0.19 / 0.00)
    0x9b330a4c15bc3e97, // mesh MSNC_VS_CascadeShadows_drawskinnedTexture_a14f0f80 (0.18 / 0.16)
    0x6318f669e4f17d65, // pixel PS_CompositeNMB_97148495 (0.18 / 0.18)
    0x7affbd5bbaa830f3, // vertex VS_PassthroughComposite_97148495 (0.18 / 0.18)
    0x1fa95eef5c15717d, // mesh MST_DS_TerrainTransform_81e6aabb (0.17 / 0.00)
    0x776d835da5ffa646, // compute CS_Gather_Classified_18_255b235d (0.16 / 0.58)
    0x6f225b641c5b0708, // compute CS_TransmissionVolumetrics_Tiled_LocalLights_ff333313 (0.00 / 0.22)
    0x922e1d0ee1e19a85, // compute CS_ShadowRenderTiledCascadesAlphaCB_9945271c (0.01 / 0.00)
    0xbe6ce5d849d51127, // compute CS_ShadowRenderTiledCascadesCB_9945271c (0.08 / 0.00)
    0xc89f7bd38af4f529, // compute CS_SceneColorTemporalResolveDualOutputDOFAware_ecd3fb1f (0.00 / 0.09)
    0x56a84ca73fca9a9c, // mesh MST_DS_TerrainTransform_81e6aabb (0.00 / 0.30)
]
