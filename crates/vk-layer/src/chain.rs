//! Busca, na cadeia `pNext` dos create-info, as structs que o loader injeta para ligar as layers.

use crate::abi::*;
use ash::vk;
use std::ffi::c_void;

/// Percorre `pNext` atrás de uma struct com o `sType` e o `function` pedidos.
unsafe fn find<T>(
    mut next: *const c_void,
    s_type: vk::StructureType,
    function: u32,
    function_of: impl Fn(*const T) -> u32,
) -> Option<*mut T> {
    while !next.is_null() {
        // SAFETY: toda struct da cadeia começa com `sType` e `pNext` (VkBaseInStructure).
        let base = next as *const vk::BaseInStructure<'_>;
        if unsafe { (*base).s_type } == s_type && function_of(next as *const T) == function {
            return Some(next as *mut T);
        }
        next = unsafe { (*base).p_next } as *const c_void;
    }
    None
}

/// # Safety
/// `info` deve apontar para um `VkInstanceCreateInfo` válido recebido do loader.
pub unsafe fn instance_link(info: *const vk::InstanceCreateInfo<'_>) -> Option<*mut LayerInstanceCreateInfo> {
    unsafe {
        find(
            (*info).p_next,
            STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO,
            LAYER_LINK_INFO,
            |p: *const LayerInstanceCreateInfo| (*p).function,
        )
    }
}

/// # Safety
/// `info` deve apontar para um `VkDeviceCreateInfo` válido recebido do loader.
pub unsafe fn device_link(info: *const vk::DeviceCreateInfo<'_>) -> Option<*mut LayerDeviceCreateInfo> {
    unsafe {
        find(
            (*info).p_next,
            STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO,
            LAYER_LINK_INFO,
            |p: *const LayerDeviceCreateInfo| (*p).function,
        )
    }
}

/// O callback que o loader oferece para inicializar objetos despacháveis criados pela layer
/// (por exemplo `VkCommandBuffer`). Sem ele, as layers abaixo não reconhecem o objeto.
///
/// # Safety
/// `info` deve apontar para um `VkDeviceCreateInfo` válido recebido do loader.
pub unsafe fn device_loader_data(info: *const vk::DeviceCreateInfo<'_>) -> Option<PfnSetDeviceLoaderData> {
    unsafe {
        let found: *mut LayerDeviceCreateInfo = find(
            (*info).p_next,
            STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO,
            LOADER_DATA_CALLBACK,
            |p: *const LayerDeviceCreateInfo| (*p).function,
        )?;
        Some((*found).u.pfn_set_device_loader_data)
    }
}

/// Uma cópia da cadeia `pNext` de um create-info, com os `pNext` religados para as cópias.
///
/// Serve para a layer acrescentar algo numa struct do jogo (ex.: features em
/// `VkPhysicalDeviceFeatures2`) sem escrever na memória dele: a API declara o create-info
/// `const`, a struct pode estar em memória somente-leitura, e a alteração persistiria numa
/// nova tentativa do jogo depois de uma falha. A cópia vive enquanto a chamada ao próximo elo
/// durar; os ponteiros dentro das structs (callbacks, listas) continuam apontando para os
/// dados do jogo, como no original.
pub struct ChainCopy {
    /// As structs copiadas, uma atrás da outra (alinhamento de ponteiro).
    buffer: Vec<usize>,
    /// `(sType, deslocamento em bytes)` de cada struct copiada, na ordem da cadeia.
    nodes: Vec<(vk::StructureType, usize)>,
}

impl ChainCopy {
    /// O começo da cadeia copiada (`pNext` do create-info patcheado).
    pub fn head(&self) -> *const c_void {
        if self.nodes.is_empty() { std::ptr::null() } else { self.buffer.as_ptr() as *const c_void }
    }

    /// A cópia da primeira struct com este `sType`, para alterar antes de repassar.
    pub fn find_mut(&mut self, s_type: vk::StructureType) -> Option<*mut c_void> {
        let offset = self.nodes.iter().find(|(t, _)| *t == s_type).map(|(_, o)| *o)?;
        Some(unsafe { (self.buffer.as_mut_ptr() as *mut u8).add(offset) as *mut c_void })
    }
}

/// Copia a cadeia que começa em `head`. `Err(sType)` se alguma struct não tem tamanho
/// conhecido (não dá para copiar o que não se sabe onde termina): quem chama degrada sem
/// patchear, em vez de escrever na struct do jogo ou perder structs da cadeia.
///
/// # Safety
/// `head` é uma cadeia `pNext` válida (ou nula), como a que o loader entrega.
pub unsafe fn copy_chain(head: *const c_void) -> Result<ChainCopy, vk::StructureType> {
    let mut nodes = Vec::new();
    let mut total = 0usize;
    let mut next = head;
    while !next.is_null() {
        let base = next as *const vk::BaseInStructure<'_>;
        let s_type = unsafe { (*base).s_type };
        let size = struct_size(s_type).ok_or(s_type)?;
        // Cada struct começa alinhada a ponteiro, como as originais.
        total = total.div_ceil(size_of::<usize>()) * size_of::<usize>();
        nodes.push((s_type, total, next, size));
        total += size;
        next = unsafe { (*base).p_next } as *const c_void;
        // Cadeia patológica (ciclo): desiste em vez de copiar para sempre dentro do jogo.
        if nodes.len() > 64 {
            return Err(s_type);
        }
    }
    let mut buffer = vec![0usize; total.div_ceil(size_of::<usize>())];
    for (i, &(_, offset, original, size)) in nodes.iter().enumerate() {
        let dst = unsafe { (buffer.as_mut_ptr() as *mut u8).add(offset) };
        unsafe { std::ptr::copy_nonoverlapping(original as *const u8, dst, size) };
        // Religa o `pNext` da cópia para a próxima cópia (ou nulo no fim).
        let following = nodes.get(i + 1).map_or(std::ptr::null(), |&(_, o, _, _)| unsafe { (buffer.as_ptr() as *const u8).add(o) as *const c_void });
        unsafe { (*(dst as *mut vk::BaseInStructure<'_>)).p_next = following as *const vk::BaseInStructure<'_> };
    }
    Ok(ChainCopy { buffer, nodes: nodes.into_iter().map(|(t, o, _, _)| (t, o)).collect() })
}

/// Tamanho das structs que podem aparecer na cadeia do `VkDeviceCreateInfo` (as que estendem
/// o create-info no `ash`, mais as do loader). Struct fora da tabela não é copiada: a layer
/// degrada e registra o motivo, em vez de adivinhar o tamanho.
fn struct_size(s_type: vk::StructureType) -> Option<usize> {
    Some(match s_type {
        STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO => size_of::<LayerDeviceCreateInfo>(),
        STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO => size_of::<LayerInstanceCreateInfo>(),
        vk::StructureType::DEVICE_DEVICE_MEMORY_REPORT_CREATE_INFO_EXT => size_of::<vk::DeviceDeviceMemoryReportCreateInfoEXT>(),
        vk::StructureType::DEVICE_DIAGNOSTICS_CONFIG_CREATE_INFO_NV => size_of::<vk::DeviceDiagnosticsConfigCreateInfoNV>(),
        vk::StructureType::DEVICE_GROUP_DEVICE_CREATE_INFO => size_of::<vk::DeviceGroupDeviceCreateInfo>(),
        vk::StructureType::DEVICE_MEMORY_OVERALLOCATION_CREATE_INFO_AMD => size_of::<vk::DeviceMemoryOverallocationCreateInfoAMD>(),
        vk::StructureType::DEVICE_PRIVATE_DATA_CREATE_INFO => size_of::<vk::DevicePrivateDataCreateInfo>(),
        vk::StructureType::DEVICE_QUEUE_SHADER_CORE_CONTROL_CREATE_INFO_ARM => size_of::<vk::DeviceQueueShaderCoreControlCreateInfoARM>(),
        vk::StructureType::PHYSICAL_DEVICE_16BIT_STORAGE_FEATURES => size_of::<vk::PhysicalDevice16BitStorageFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_4444_FORMATS_FEATURES_EXT => size_of::<vk::PhysicalDevice4444FormatsFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_8BIT_STORAGE_FEATURES => size_of::<vk::PhysicalDevice8BitStorageFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_ACCELERATION_STRUCTURE_FEATURES_KHR => size_of::<vk::PhysicalDeviceAccelerationStructureFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_ADDRESS_BINDING_REPORT_FEATURES_EXT => size_of::<vk::PhysicalDeviceAddressBindingReportFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_AMIGO_PROFILING_FEATURES_SEC => size_of::<vk::PhysicalDeviceAmigoProfilingFeaturesSEC>(),
        vk::StructureType::PHYSICAL_DEVICE_ASTC_DECODE_FEATURES_EXT => size_of::<vk::PhysicalDeviceASTCDecodeFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_ATTACHMENT_FEEDBACK_LOOP_LAYOUT_FEATURES_EXT => size_of::<vk::PhysicalDeviceAttachmentFeedbackLoopLayoutFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_BLEND_OPERATION_ADVANCED_FEATURES_EXT => size_of::<vk::PhysicalDeviceBlendOperationAdvancedFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_BORDER_COLOR_SWIZZLE_FEATURES_EXT => size_of::<vk::PhysicalDeviceBorderColorSwizzleFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_BUFFER_DEVICE_ADDRESS_FEATURES => size_of::<vk::PhysicalDeviceBufferDeviceAddressFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_BUFFER_DEVICE_ADDRESS_FEATURES_EXT => size_of::<vk::PhysicalDeviceBufferDeviceAddressFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_CLUSTER_CULLING_SHADER_FEATURES_HUAWEI => size_of::<vk::PhysicalDeviceClusterCullingShaderFeaturesHUAWEI>(),
        vk::StructureType::PHYSICAL_DEVICE_COHERENT_MEMORY_FEATURES_AMD => size_of::<vk::PhysicalDeviceCoherentMemoryFeaturesAMD>(),
        vk::StructureType::PHYSICAL_DEVICE_COLOR_WRITE_ENABLE_FEATURES_EXT => size_of::<vk::PhysicalDeviceColorWriteEnableFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_COMPUTE_SHADER_DERIVATIVES_FEATURES_NV => size_of::<vk::PhysicalDeviceComputeShaderDerivativesFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_CONDITIONAL_RENDERING_FEATURES_EXT => size_of::<vk::PhysicalDeviceConditionalRenderingFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_COOPERATIVE_MATRIX_FEATURES_KHR => size_of::<vk::PhysicalDeviceCooperativeMatrixFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_COOPERATIVE_MATRIX_FEATURES_NV => size_of::<vk::PhysicalDeviceCooperativeMatrixFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_COPY_MEMORY_INDIRECT_FEATURES_NV => size_of::<vk::PhysicalDeviceCopyMemoryIndirectFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_CORNER_SAMPLED_IMAGE_FEATURES_NV => size_of::<vk::PhysicalDeviceCornerSampledImageFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_COVERAGE_REDUCTION_MODE_FEATURES_NV => size_of::<vk::PhysicalDeviceCoverageReductionModeFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_CUBIC_CLAMP_FEATURES_QCOM => size_of::<vk::PhysicalDeviceCubicClampFeaturesQCOM>(),
        vk::StructureType::PHYSICAL_DEVICE_CUBIC_WEIGHTS_FEATURES_QCOM => size_of::<vk::PhysicalDeviceCubicWeightsFeaturesQCOM>(),
        vk::StructureType::PHYSICAL_DEVICE_CUDA_KERNEL_LAUNCH_FEATURES_NV => size_of::<vk::PhysicalDeviceCudaKernelLaunchFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_CUSTOM_BORDER_COLOR_FEATURES_EXT => size_of::<vk::PhysicalDeviceCustomBorderColorFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_DEPTH_BIAS_CONTROL_FEATURES_EXT => size_of::<vk::PhysicalDeviceDepthBiasControlFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_DEPTH_CLAMP_ZERO_ONE_FEATURES_EXT => size_of::<vk::PhysicalDeviceDepthClampZeroOneFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_DEPTH_CLIP_CONTROL_FEATURES_EXT => size_of::<vk::PhysicalDeviceDepthClipControlFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_DEPTH_CLIP_ENABLE_FEATURES_EXT => size_of::<vk::PhysicalDeviceDepthClipEnableFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_DESCRIPTOR_BUFFER_FEATURES_EXT => size_of::<vk::PhysicalDeviceDescriptorBufferFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_DESCRIPTOR_INDEXING_FEATURES => size_of::<vk::PhysicalDeviceDescriptorIndexingFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_DESCRIPTOR_POOL_OVERALLOCATION_FEATURES_NV => size_of::<vk::PhysicalDeviceDescriptorPoolOverallocationFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_DESCRIPTOR_SET_HOST_MAPPING_FEATURES_VALVE => size_of::<vk::PhysicalDeviceDescriptorSetHostMappingFeaturesVALVE>(),
        vk::StructureType::PHYSICAL_DEVICE_DEVICE_GENERATED_COMMANDS_COMPUTE_FEATURES_NV => size_of::<vk::PhysicalDeviceDeviceGeneratedCommandsComputeFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_DEVICE_GENERATED_COMMANDS_FEATURES_NV => size_of::<vk::PhysicalDeviceDeviceGeneratedCommandsFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_DEVICE_MEMORY_REPORT_FEATURES_EXT => size_of::<vk::PhysicalDeviceDeviceMemoryReportFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_DIAGNOSTICS_CONFIG_FEATURES_NV => size_of::<vk::PhysicalDeviceDiagnosticsConfigFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_DISPLACEMENT_MICROMAP_FEATURES_NV => size_of::<vk::PhysicalDeviceDisplacementMicromapFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_DYNAMIC_RENDERING_FEATURES => size_of::<vk::PhysicalDeviceDynamicRenderingFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_DYNAMIC_RENDERING_LOCAL_READ_FEATURES_KHR => size_of::<vk::PhysicalDeviceDynamicRenderingLocalReadFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_EXCLUSIVE_SCISSOR_FEATURES_NV => size_of::<vk::PhysicalDeviceExclusiveScissorFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_2_FEATURES_EXT => size_of::<vk::PhysicalDeviceExtendedDynamicState2FeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_3_FEATURES_EXT => size_of::<vk::PhysicalDeviceExtendedDynamicState3FeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_FEATURES_EXT => size_of::<vk::PhysicalDeviceExtendedDynamicStateFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_EXTENDED_SPARSE_ADDRESS_SPACE_FEATURES_NV => size_of::<vk::PhysicalDeviceExtendedSparseAddressSpaceFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_EXTERNAL_FORMAT_RESOLVE_FEATURES_ANDROID => size_of::<vk::PhysicalDeviceExternalFormatResolveFeaturesANDROID>(),
        vk::StructureType::PHYSICAL_DEVICE_EXTERNAL_MEMORY_RDMA_FEATURES_NV => size_of::<vk::PhysicalDeviceExternalMemoryRDMAFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_EXTERNAL_MEMORY_SCREEN_BUFFER_FEATURES_QNX => size_of::<vk::PhysicalDeviceExternalMemoryScreenBufferFeaturesQNX>(),
        vk::StructureType::PHYSICAL_DEVICE_FAULT_FEATURES_EXT => size_of::<vk::PhysicalDeviceFaultFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_FEATURES_2 => size_of::<vk::PhysicalDeviceFeatures2>(),
        vk::StructureType::PHYSICAL_DEVICE_FRAGMENT_DENSITY_MAP_2_FEATURES_EXT => size_of::<vk::PhysicalDeviceFragmentDensityMap2FeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_FRAGMENT_DENSITY_MAP_FEATURES_EXT => size_of::<vk::PhysicalDeviceFragmentDensityMapFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_FRAGMENT_DENSITY_MAP_OFFSET_FEATURES_QCOM => size_of::<vk::PhysicalDeviceFragmentDensityMapOffsetFeaturesQCOM>(),
        vk::StructureType::PHYSICAL_DEVICE_FRAGMENT_SHADER_BARYCENTRIC_FEATURES_KHR => size_of::<vk::PhysicalDeviceFragmentShaderBarycentricFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_FRAGMENT_SHADER_INTERLOCK_FEATURES_EXT => size_of::<vk::PhysicalDeviceFragmentShaderInterlockFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_ENUMS_FEATURES_NV => size_of::<vk::PhysicalDeviceFragmentShadingRateEnumsFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_FEATURES_KHR => size_of::<vk::PhysicalDeviceFragmentShadingRateFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_FRAME_BOUNDARY_FEATURES_EXT => size_of::<vk::PhysicalDeviceFrameBoundaryFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_GLOBAL_PRIORITY_QUERY_FEATURES_KHR => size_of::<vk::PhysicalDeviceGlobalPriorityQueryFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_GRAPHICS_PIPELINE_LIBRARY_FEATURES_EXT => size_of::<vk::PhysicalDeviceGraphicsPipelineLibraryFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_HOST_IMAGE_COPY_FEATURES_EXT => size_of::<vk::PhysicalDeviceHostImageCopyFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_HOST_QUERY_RESET_FEATURES => size_of::<vk::PhysicalDeviceHostQueryResetFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_IMAGELESS_FRAMEBUFFER_FEATURES => size_of::<vk::PhysicalDeviceImagelessFramebufferFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_IMAGE_2D_VIEW_OF_3D_FEATURES_EXT => size_of::<vk::PhysicalDeviceImage2DViewOf3DFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_IMAGE_COMPRESSION_CONTROL_FEATURES_EXT => size_of::<vk::PhysicalDeviceImageCompressionControlFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_IMAGE_PROCESSING_2_FEATURES_QCOM => size_of::<vk::PhysicalDeviceImageProcessing2FeaturesQCOM>(),
        vk::StructureType::PHYSICAL_DEVICE_IMAGE_PROCESSING_FEATURES_QCOM => size_of::<vk::PhysicalDeviceImageProcessingFeaturesQCOM>(),
        vk::StructureType::PHYSICAL_DEVICE_IMAGE_ROBUSTNESS_FEATURES => size_of::<vk::PhysicalDeviceImageRobustnessFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_IMAGE_SLICED_VIEW_OF_3D_FEATURES_EXT => size_of::<vk::PhysicalDeviceImageSlicedViewOf3DFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_IMAGE_VIEW_MIN_LOD_FEATURES_EXT => size_of::<vk::PhysicalDeviceImageViewMinLodFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_INDEX_TYPE_UINT8_FEATURES_KHR => size_of::<vk::PhysicalDeviceIndexTypeUint8FeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_INHERITED_VIEWPORT_SCISSOR_FEATURES_NV => size_of::<vk::PhysicalDeviceInheritedViewportScissorFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_INLINE_UNIFORM_BLOCK_FEATURES => size_of::<vk::PhysicalDeviceInlineUniformBlockFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_INVOCATION_MASK_FEATURES_HUAWEI => size_of::<vk::PhysicalDeviceInvocationMaskFeaturesHUAWEI>(),
        vk::StructureType::PHYSICAL_DEVICE_LEGACY_DITHERING_FEATURES_EXT => size_of::<vk::PhysicalDeviceLegacyDitheringFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_LINEAR_COLOR_ATTACHMENT_FEATURES_NV => size_of::<vk::PhysicalDeviceLinearColorAttachmentFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_LINE_RASTERIZATION_FEATURES_KHR => size_of::<vk::PhysicalDeviceLineRasterizationFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_MAINTENANCE_4_FEATURES => size_of::<vk::PhysicalDeviceMaintenance4Features>(),
        vk::StructureType::PHYSICAL_DEVICE_MAINTENANCE_5_FEATURES_KHR => size_of::<vk::PhysicalDeviceMaintenance5FeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_MAINTENANCE_6_FEATURES_KHR => size_of::<vk::PhysicalDeviceMaintenance6FeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_MAP_MEMORY_PLACED_FEATURES_EXT => size_of::<vk::PhysicalDeviceMapMemoryPlacedFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_MEMORY_DECOMPRESSION_FEATURES_NV => size_of::<vk::PhysicalDeviceMemoryDecompressionFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_MEMORY_PRIORITY_FEATURES_EXT => size_of::<vk::PhysicalDeviceMemoryPriorityFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_MESH_SHADER_FEATURES_EXT => size_of::<vk::PhysicalDeviceMeshShaderFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_MESH_SHADER_FEATURES_NV => size_of::<vk::PhysicalDeviceMeshShaderFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_MULTIVIEW_FEATURES => size_of::<vk::PhysicalDeviceMultiviewFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_MULTIVIEW_PER_VIEW_RENDER_AREAS_FEATURES_QCOM => size_of::<vk::PhysicalDeviceMultiviewPerViewRenderAreasFeaturesQCOM>(),
        vk::StructureType::PHYSICAL_DEVICE_MULTIVIEW_PER_VIEW_VIEWPORTS_FEATURES_QCOM => size_of::<vk::PhysicalDeviceMultiviewPerViewViewportsFeaturesQCOM>(),
        vk::StructureType::PHYSICAL_DEVICE_MULTI_DRAW_FEATURES_EXT => size_of::<vk::PhysicalDeviceMultiDrawFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_MUTABLE_DESCRIPTOR_TYPE_FEATURES_EXT => size_of::<vk::PhysicalDeviceMutableDescriptorTypeFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_NESTED_COMMAND_BUFFER_FEATURES_EXT => size_of::<vk::PhysicalDeviceNestedCommandBufferFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_NON_SEAMLESS_CUBE_MAP_FEATURES_EXT => size_of::<vk::PhysicalDeviceNonSeamlessCubeMapFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_OPACITY_MICROMAP_FEATURES_EXT => size_of::<vk::PhysicalDeviceOpacityMicromapFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_OPTICAL_FLOW_FEATURES_NV => size_of::<vk::PhysicalDeviceOpticalFlowFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_PAGEABLE_DEVICE_LOCAL_MEMORY_FEATURES_EXT => size_of::<vk::PhysicalDevicePageableDeviceLocalMemoryFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_PERFORMANCE_QUERY_FEATURES_KHR => size_of::<vk::PhysicalDevicePerformanceQueryFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_PER_STAGE_DESCRIPTOR_SET_FEATURES_NV => size_of::<vk::PhysicalDevicePerStageDescriptorSetFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_PIPELINE_CREATION_CACHE_CONTROL_FEATURES => size_of::<vk::PhysicalDevicePipelineCreationCacheControlFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_PIPELINE_EXECUTABLE_PROPERTIES_FEATURES_KHR => size_of::<vk::PhysicalDevicePipelineExecutablePropertiesFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_PIPELINE_LIBRARY_GROUP_HANDLES_FEATURES_EXT => size_of::<vk::PhysicalDevicePipelineLibraryGroupHandlesFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_PIPELINE_PROPERTIES_FEATURES_EXT => size_of::<vk::PhysicalDevicePipelinePropertiesFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_PIPELINE_PROTECTED_ACCESS_FEATURES_EXT => size_of::<vk::PhysicalDevicePipelineProtectedAccessFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_PIPELINE_ROBUSTNESS_FEATURES_EXT => size_of::<vk::PhysicalDevicePipelineRobustnessFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_PORTABILITY_SUBSET_FEATURES_KHR => size_of::<vk::PhysicalDevicePortabilitySubsetFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_PRESENT_BARRIER_FEATURES_NV => size_of::<vk::PhysicalDevicePresentBarrierFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_PRESENT_ID_FEATURES_KHR => size_of::<vk::PhysicalDevicePresentIdFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_PRESENT_WAIT_FEATURES_KHR => size_of::<vk::PhysicalDevicePresentWaitFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_PRIMITIVES_GENERATED_QUERY_FEATURES_EXT => size_of::<vk::PhysicalDevicePrimitivesGeneratedQueryFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_PRIMITIVE_TOPOLOGY_LIST_RESTART_FEATURES_EXT => size_of::<vk::PhysicalDevicePrimitiveTopologyListRestartFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_PRIVATE_DATA_FEATURES => size_of::<vk::PhysicalDevicePrivateDataFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_PROTECTED_MEMORY_FEATURES => size_of::<vk::PhysicalDeviceProtectedMemoryFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_PROVOKING_VERTEX_FEATURES_EXT => size_of::<vk::PhysicalDeviceProvokingVertexFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_RAW_ACCESS_CHAINS_FEATURES_NV => size_of::<vk::PhysicalDeviceRawAccessChainsFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_RAY_QUERY_FEATURES_KHR => size_of::<vk::PhysicalDeviceRayQueryFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_RAY_TRACING_INVOCATION_REORDER_FEATURES_NV => size_of::<vk::PhysicalDeviceRayTracingInvocationReorderFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_RAY_TRACING_MAINTENANCE_1_FEATURES_KHR => size_of::<vk::PhysicalDeviceRayTracingMaintenance1FeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_RAY_TRACING_MOTION_BLUR_FEATURES_NV => size_of::<vk::PhysicalDeviceRayTracingMotionBlurFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_RAY_TRACING_PIPELINE_FEATURES_KHR => size_of::<vk::PhysicalDeviceRayTracingPipelineFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_RAY_TRACING_POSITION_FETCH_FEATURES_KHR => size_of::<vk::PhysicalDeviceRayTracingPositionFetchFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_RAY_TRACING_VALIDATION_FEATURES_NV => size_of::<vk::PhysicalDeviceRayTracingValidationFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_RELAXED_LINE_RASTERIZATION_FEATURES_IMG => size_of::<vk::PhysicalDeviceRelaxedLineRasterizationFeaturesIMG>(),
        vk::StructureType::PHYSICAL_DEVICE_RENDER_PASS_STRIPED_FEATURES_ARM => size_of::<vk::PhysicalDeviceRenderPassStripedFeaturesARM>(),
        vk::StructureType::PHYSICAL_DEVICE_REPRESENTATIVE_FRAGMENT_TEST_FEATURES_NV => size_of::<vk::PhysicalDeviceRepresentativeFragmentTestFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_RGBA10X6_FORMATS_FEATURES_EXT => size_of::<vk::PhysicalDeviceRGBA10X6FormatsFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT => size_of::<vk::PhysicalDeviceRobustness2FeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_SAMPLER_YCBCR_CONVERSION_FEATURES => size_of::<vk::PhysicalDeviceSamplerYcbcrConversionFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_SCALAR_BLOCK_LAYOUT_FEATURES => size_of::<vk::PhysicalDeviceScalarBlockLayoutFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_SCHEDULING_CONTROLS_FEATURES_ARM => size_of::<vk::PhysicalDeviceSchedulingControlsFeaturesARM>(),
        vk::StructureType::PHYSICAL_DEVICE_SEPARATE_DEPTH_STENCIL_LAYOUTS_FEATURES => size_of::<vk::PhysicalDeviceSeparateDepthStencilLayoutsFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_ATOMIC_FLOAT16_VECTOR_FEATURES_NV => size_of::<vk::PhysicalDeviceShaderAtomicFloat16VectorFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_ATOMIC_FLOAT_2_FEATURES_EXT => size_of::<vk::PhysicalDeviceShaderAtomicFloat2FeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_ATOMIC_FLOAT_FEATURES_EXT => size_of::<vk::PhysicalDeviceShaderAtomicFloatFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_ATOMIC_INT64_FEATURES => size_of::<vk::PhysicalDeviceShaderAtomicInt64Features>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_CLOCK_FEATURES_KHR => size_of::<vk::PhysicalDeviceShaderClockFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_CORE_BUILTINS_FEATURES_ARM => size_of::<vk::PhysicalDeviceShaderCoreBuiltinsFeaturesARM>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_DEMOTE_TO_HELPER_INVOCATION_FEATURES => size_of::<vk::PhysicalDeviceShaderDemoteToHelperInvocationFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_DRAW_PARAMETERS_FEATURES => size_of::<vk::PhysicalDeviceShaderDrawParametersFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_ENQUEUE_FEATURES_AMDX => size_of::<vk::PhysicalDeviceShaderEnqueueFeaturesAMDX>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_EXPECT_ASSUME_FEATURES_KHR => size_of::<vk::PhysicalDeviceShaderExpectAssumeFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_FLOAT16_INT8_FEATURES => size_of::<vk::PhysicalDeviceShaderFloat16Int8Features>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_FLOAT_CONTROLS_2_FEATURES_KHR => size_of::<vk::PhysicalDeviceShaderFloatControls2FeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_IMAGE_ATOMIC_INT64_FEATURES_EXT => size_of::<vk::PhysicalDeviceShaderImageAtomicInt64FeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_IMAGE_FOOTPRINT_FEATURES_NV => size_of::<vk::PhysicalDeviceShaderImageFootprintFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_INTEGER_DOT_PRODUCT_FEATURES => size_of::<vk::PhysicalDeviceShaderIntegerDotProductFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_INTEGER_FUNCTIONS_2_FEATURES_INTEL => size_of::<vk::PhysicalDeviceShaderIntegerFunctions2FeaturesINTEL>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_MAXIMAL_RECONVERGENCE_FEATURES_KHR => size_of::<vk::PhysicalDeviceShaderMaximalReconvergenceFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_MODULE_IDENTIFIER_FEATURES_EXT => size_of::<vk::PhysicalDeviceShaderModuleIdentifierFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_OBJECT_FEATURES_EXT => size_of::<vk::PhysicalDeviceShaderObjectFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_QUAD_CONTROL_FEATURES_KHR => size_of::<vk::PhysicalDeviceShaderQuadControlFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_SM_BUILTINS_FEATURES_NV => size_of::<vk::PhysicalDeviceShaderSMBuiltinsFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_SUBGROUP_EXTENDED_TYPES_FEATURES => size_of::<vk::PhysicalDeviceShaderSubgroupExtendedTypesFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_SUBGROUP_ROTATE_FEATURES_KHR => size_of::<vk::PhysicalDeviceShaderSubgroupRotateFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_TERMINATE_INVOCATION_FEATURES => size_of::<vk::PhysicalDeviceShaderTerminateInvocationFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADER_TILE_IMAGE_FEATURES_EXT => size_of::<vk::PhysicalDeviceShaderTileImageFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_SHADING_RATE_IMAGE_FEATURES_NV => size_of::<vk::PhysicalDeviceShadingRateImageFeaturesNV>(),
        vk::StructureType::PHYSICAL_DEVICE_SUBGROUP_SIZE_CONTROL_FEATURES => size_of::<vk::PhysicalDeviceSubgroupSizeControlFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_SUBPASS_MERGE_FEEDBACK_FEATURES_EXT => size_of::<vk::PhysicalDeviceSubpassMergeFeedbackFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_SUBPASS_SHADING_FEATURES_HUAWEI => size_of::<vk::PhysicalDeviceSubpassShadingFeaturesHUAWEI>(),
        vk::StructureType::PHYSICAL_DEVICE_SWAPCHAIN_MAINTENANCE_1_FEATURES_EXT => size_of::<vk::PhysicalDeviceSwapchainMaintenance1FeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_SYNCHRONIZATION_2_FEATURES => size_of::<vk::PhysicalDeviceSynchronization2Features>(),
        vk::StructureType::PHYSICAL_DEVICE_TEXEL_BUFFER_ALIGNMENT_FEATURES_EXT => size_of::<vk::PhysicalDeviceTexelBufferAlignmentFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_TEXTURE_COMPRESSION_ASTC_HDR_FEATURES => size_of::<vk::PhysicalDeviceTextureCompressionASTCHDRFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_TILE_PROPERTIES_FEATURES_QCOM => size_of::<vk::PhysicalDeviceTilePropertiesFeaturesQCOM>(),
        vk::StructureType::PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES => size_of::<vk::PhysicalDeviceTimelineSemaphoreFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_TRANSFORM_FEEDBACK_FEATURES_EXT => size_of::<vk::PhysicalDeviceTransformFeedbackFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_UNIFORM_BUFFER_STANDARD_LAYOUT_FEATURES => size_of::<vk::PhysicalDeviceUniformBufferStandardLayoutFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_VARIABLE_POINTERS_FEATURES => size_of::<vk::PhysicalDeviceVariablePointersFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_VERTEX_ATTRIBUTE_DIVISOR_FEATURES_KHR => size_of::<vk::PhysicalDeviceVertexAttributeDivisorFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_VERTEX_INPUT_DYNAMIC_STATE_FEATURES_EXT => size_of::<vk::PhysicalDeviceVertexInputDynamicStateFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_VIDEO_MAINTENANCE_1_FEATURES_KHR => size_of::<vk::PhysicalDeviceVideoMaintenance1FeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_1_FEATURES => size_of::<vk::PhysicalDeviceVulkan11Features>(),
        vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_2_FEATURES => size_of::<vk::PhysicalDeviceVulkan12Features>(),
        vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_3_FEATURES => size_of::<vk::PhysicalDeviceVulkan13Features>(),
        vk::StructureType::PHYSICAL_DEVICE_VULKAN_MEMORY_MODEL_FEATURES => size_of::<vk::PhysicalDeviceVulkanMemoryModelFeatures>(),
        vk::StructureType::PHYSICAL_DEVICE_WORKGROUP_MEMORY_EXPLICIT_LAYOUT_FEATURES_KHR => size_of::<vk::PhysicalDeviceWorkgroupMemoryExplicitLayoutFeaturesKHR>(),
        vk::StructureType::PHYSICAL_DEVICE_YCBCR_2_PLANE_444_FORMATS_FEATURES_EXT => size_of::<vk::PhysicalDeviceYcbcr2Plane444FormatsFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_YCBCR_DEGAMMA_FEATURES_QCOM => size_of::<vk::PhysicalDeviceYcbcrDegammaFeaturesQCOM>(),
        vk::StructureType::PHYSICAL_DEVICE_YCBCR_IMAGE_ARRAYS_FEATURES_EXT => size_of::<vk::PhysicalDeviceYcbcrImageArraysFeaturesEXT>(),
        vk::StructureType::PHYSICAL_DEVICE_ZERO_INITIALIZE_WORKGROUP_MEMORY_FEATURES => size_of::<vk::PhysicalDeviceZeroInitializeWorkgroupMemoryFeatures>(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    #[test]
    fn finds_instance_link_behind_other_structs() {
        let mut link = LayerInstanceLink {
            p_next: ptr::null_mut(),
            pfn_next_get_instance_proc_addr: dummy_gipa,
            pfn_next_get_physical_device_proc_addr: None,
        };
        let loader = LayerInstanceCreateInfo {
            s_type: STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO,
            p_next: ptr::null(),
            function: LAYER_LINK_INFO,
            u: LayerInstanceCreateInfoData { p_layer_info: &mut link },
        };
        // Uma struct qualquer (sType diferente) na frente da do loader.
        let other = vk::BaseInStructure {
            s_type: vk::StructureType::VALIDATION_FEATURES_EXT,
            p_next: &loader as *const _ as *const vk::BaseInStructure<'_>,
            _marker: Default::default(),
        };
        let mut info = vk::InstanceCreateInfo::default();
        info.p_next = &other as *const _ as *const c_void;

        let found = unsafe { instance_link(&info) }.expect("deveria achar");
        assert_eq!(found as *const _, &loader as *const _);
    }

    #[test]
    fn finds_loader_data_callback_next_to_the_link_info() {
        unsafe extern "system" fn set_data(_: vk::Device, _: *mut c_void) -> vk::Result {
            vk::Result::SUCCESS
        }
        let callback = LayerDeviceCreateInfo {
            s_type: STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO,
            p_next: ptr::null(),
            function: LOADER_DATA_CALLBACK,
            u: LayerDeviceCreateInfoData { pfn_set_device_loader_data: set_data },
        };
        let link = LayerDeviceCreateInfo {
            s_type: STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO,
            p_next: &callback as *const _ as *const c_void,
            function: LAYER_LINK_INFO,
            u: LayerDeviceCreateInfoData { p_layer_info: ptr::null_mut() },
        };
        let mut info = vk::DeviceCreateInfo::default();
        info.p_next = &link as *const _ as *const c_void;

        let found = unsafe { device_loader_data(&info) }.expect("deveria achar o callback");
        let expected: PfnSetDeviceLoaderData = set_data;
        assert_eq!(found as usize, expected as usize);
        // O link continua achável pela outra função, e cada busca distingue o `function`.
        assert_eq!(unsafe { device_link(&info) }.unwrap() as *const _, &link as *const _);
    }

    #[test]
    fn returns_none_without_loader_struct() {
        let info = vk::InstanceCreateInfo::default();
        assert!(unsafe { instance_link(&info) }.is_none());
    }

    unsafe extern "system" fn dummy_gipa(_: vk::Instance, _: *const std::ffi::c_char) -> vk::PFN_vkVoidFunction {
        None
    }

    #[test]
    fn copy_chain_copies_every_struct_and_relinks_without_touching_the_original() {
        // Vulkan 1.2 -> Features2 -> timeline semaphore, como um jogo moderno monta.
        let mut timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default().timeline_semaphore(true);
        let mut features2 = vk::PhysicalDeviceFeatures2::default();
        features2.features.shader_image_gather_extended = vk::FALSE;
        features2.p_next = &mut timeline as *mut _ as *mut c_void;
        let mut vulkan12 = vk::PhysicalDeviceVulkan12Features::default().timeline_semaphore(true);
        vulkan12.p_next = &mut features2 as *mut _ as *mut c_void;

        let mut copy = unsafe { copy_chain(&vulkan12 as *const _ as *const c_void) }.unwrap_or_else(|t| panic!("copiar a cadeia: sType {}", t.as_raw()));
        // A ordem e os valores se preservam na cópia.
        let head = copy.head() as *const vk::BaseInStructure<'_>;
        assert!(unsafe { (*head).s_type } == vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_2_FEATURES);
        let second = unsafe { (*head).p_next };
        assert!(unsafe { (*second).s_type } == vk::StructureType::PHYSICAL_DEVICE_FEATURES_2);
        let third = unsafe { (*second).p_next };
        assert!(unsafe { (*third).s_type } == vk::StructureType::PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES);
        assert!(unsafe { (*third).p_next }.is_null());
        assert_eq!(unsafe { (*(third as *const vk::PhysicalDeviceTimelineSemaphoreFeatures<'_>)).timeline_semaphore }, vk::TRUE);

        // Alterar a cópia (ligar a feature extra) não escreve na struct do jogo.
        let copied = copy.find_mut(vk::StructureType::PHYSICAL_DEVICE_FEATURES_2).expect("features2 na cópia") as *mut vk::PhysicalDeviceFeatures2<'_>;
        unsafe { (*copied).features.shader_image_gather_extended = vk::TRUE };
        assert_eq!(features2.features.shader_image_gather_extended, vk::FALSE, "a struct do jogo ficou intacta");
        assert_eq!(unsafe { (*copied).features.shader_image_gather_extended }, vk::TRUE);
    }

    #[test]
    fn copy_chain_refuses_a_struct_it_does_not_know_the_size_of() {
        let unknown = vk::BaseInStructure { s_type: vk::StructureType::from_raw(999_999), p_next: ptr::null(), _marker: Default::default() };
        assert!(unsafe { copy_chain(&unknown as *const _ as *const c_void) }.err() == Some(vk::StructureType::from_raw(999_999)));
        assert!(unsafe { copy_chain(ptr::null()) }.unwrap_or_else(|t| panic!("cadeia vazia: sType {}", t.as_raw())).head().is_null());
    }
}
