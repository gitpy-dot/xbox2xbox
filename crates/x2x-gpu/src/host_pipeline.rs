//! Explicit host D3D12 pipeline states over caller-supplied host bytecode.
//!
//! Conversion is CPU-only. The COM call is made only by an explicit
//! [`crate::host::HostDevice`] factory, and all nested input-layout storage and
//! render-target formats remain owned by the prepared description until that
//! synchronous call returns. No console shader is translated here.

#![cfg(windows)]

use std::ffi::{CString, c_void};
use std::marker::PhantomData;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_BLEND, D3D12_BLEND_DESC, D3D12_BLEND_OP, D3D12_COMPARISON_FUNC,
    D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_CONSERVATIVE_RASTERIZATION_MODE, D3D12_CULL_MODE,
    D3D12_DEPTH_STENCIL_DESC, D3D12_DEPTH_STENCILOP_DESC, D3D12_DEPTH_WRITE_MASK, D3D12_FILL_MODE,
    D3D12_GRAPHICS_PIPELINE_STATE_DESC, D3D12_INDEX_BUFFER_STRIP_CUT_VALUE,
    D3D12_INPUT_CLASSIFICATION, D3D12_INPUT_ELEMENT_DESC, D3D12_INPUT_LAYOUT_DESC, D3D12_LOGIC_OP,
    D3D12_PIPELINE_STATE_FLAGS, D3D12_PRIMITIVE_TOPOLOGY_TYPE, D3D12_RASTERIZER_DESC,
    D3D12_RENDER_TARGET_BLEND_DESC, D3D12_RT_FORMAT_ARRAY, D3D12_SHADER_BYTECODE, D3D12_STENCIL_OP,
    ID3D12Device, ID3D12PipelineState, ID3D12RootSignature,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_D16_UNORM, DXGI_FORMAT_D24_UNORM_S8_UINT, DXGI_FORMAT_D32_FLOAT,
    DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R8_SINT, DXGI_FORMAT_R8_UINT,
    DXGI_FORMAT_R8G8_SINT, DXGI_FORMAT_R8G8_UINT, DXGI_FORMAT_R8G8B8A8_SINT,
    DXGI_FORMAT_R8G8B8A8_UINT, DXGI_FORMAT_R10G10B10A2_UINT, DXGI_FORMAT_R16_SINT,
    DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R16G16_SINT, DXGI_FORMAT_R16G16_UINT,
    DXGI_FORMAT_R16G16B16A16_SINT, DXGI_FORMAT_R16G16B16A16_UINT, DXGI_FORMAT_R32_SINT,
    DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32_SINT, DXGI_FORMAT_R32G32_UINT,
    DXGI_FORMAT_R32G32B32_SINT, DXGI_FORMAT_R32G32B32_UINT, DXGI_FORMAT_R32G32B32A32_SINT,
    DXGI_FORMAT_R32G32B32A32_UINT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::core::{Interface, PCSTR};

use crate::host::{HostDevice, HostError, HostResult};
use crate::host_root::HostRootSignature;
use crate::pipeline::{
    BlendDesc, DepthStencilDesc, GraphicsStateDesc, InputElementDesc, PipelineStateDesc,
    RasterizerDesc, RenderTargetBlendDesc, Shader, ShaderKind, StencilOpDesc,
};

const KNOWN_PIPELINE_FLAGS: u32 = 0x0000_000f;

/// An owned host pipeline-state COM object.
///
/// The device and root signature are retained alongside the pipeline so their
/// lifetimes cannot end while this wrapper is in use.
pub struct HostPipelineState {
    _device: ID3D12Device,
    pipeline: ID3D12PipelineState,
    _root: ID3D12RootSignature,
}

impl HostPipelineState {
    pub(crate) fn graphics(
        device: &HostDevice,
        root: &HostRootSignature,
        source: &PipelineStateDesc,
    ) -> HostResult<Self> {
        let mut prepared = GraphicsPipelineDesc::new(source)?;
        prepared.attach_root(root);
        // SAFETY: `device` is live; `prepared` owns the input elements and
        // semantic names, keeps the shader source borrowed and alive, and holds
        // every inline state value for this synchronous COM call.
        let pipeline: ID3D12PipelineState =
            unsafe { device.raw().CreateGraphicsPipelineState(&prepared.desc)? };
        Ok(Self {
            _device: device.raw().clone(),
            pipeline,
            _root: root.raw().clone(),
        })
    }

    pub(crate) fn compute(
        device: &HostDevice,
        root: &HostRootSignature,
        source: &PipelineStateDesc,
    ) -> HostResult<Self> {
        let mut prepared = ComputePipelineDesc::new(source)?;
        prepared.attach_root(root);
        // SAFETY: `device` is live and `prepared` keeps the borrowed compute
        // bytecode and all inline state alive for this synchronous COM call.
        let pipeline: ID3D12PipelineState =
            unsafe { device.raw().CreateComputePipelineState(&prepared.desc)? };
        Ok(Self {
            _device: device.raw().clone(),
            pipeline,
            _root: root.raw().clone(),
        })
    }

    /// Returns the underlying `ID3D12PipelineState`.
    #[must_use]
    pub fn raw(&self) -> &ID3D12PipelineState {
        &self.pipeline
    }

    /// Returns whether this pipeline was created by `device`.
    pub(crate) fn is_from_device(&self, device: &ID3D12Device) -> bool {
        self._device.as_raw() == device.as_raw()
    }
}

/// Semantic-name allocations and the input descriptors that point into them.
struct OwnedInputLayout {
    _names: Vec<CString>,
    elements: Vec<D3D12_INPUT_ELEMENT_DESC>,
}

impl OwnedInputLayout {
    fn new(source: &[InputElementDesc]) -> HostResult<Self> {
        let mut names = Vec::with_capacity(source.len());
        for element in source {
            validate_input_element(element)?;
            let name = CString::new(element.semantic_name.as_str())
                .map_err(|_| HostError::ValidationFailed("input semantic name contains NUL"))?;
            names.push(name);
        }
        let elements = source
            .iter()
            .zip(&names)
            .map(|(element, name)| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                SemanticIndex: element.semantic_index,
                Format: DXGI_FORMAT(element.format),
                InputSlot: element.input_slot,
                AlignedByteOffset: element.aligned_byte_offset,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION(element.input_slot_class),
                InstanceDataStepRate: element.instance_data_step_rate,
            })
            .collect();
        Ok(Self {
            _names: names,
            elements,
        })
    }

    fn desc(&self) -> D3D12_INPUT_LAYOUT_DESC {
        D3D12_INPUT_LAYOUT_DESC {
            pInputElementDescs: if self.elements.is_empty() {
                std::ptr::null()
            } else {
                self.elements.as_ptr()
            },
            NumElements: self.elements.len() as u32,
        }
    }
}

/// A host graphics description together with all storage its pointers name.
struct GraphicsPipelineDesc<'a> {
    desc: D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    input_layout: OwnedInputLayout,
    render_targets: D3D12_RT_FORMAT_ARRAY,
    _source: PhantomData<&'a PipelineStateDesc>,
}

impl<'a> GraphicsPipelineDesc<'a> {
    fn new(source: &'a PipelineStateDesc) -> HostResult<Self> {
        validate_common(source)?;
        let graphics = source.graphics.as_ref().ok_or(HostError::ValidationFailed(
            "graphics pipeline state is missing",
        ))?;
        reject_unsupported_shaders(&source.shaders)?;
        let shaders = graphics_shaders(source)?;
        validate_graphics_state(graphics, shaders.hull.is_some())?;

        let input_layout = OwnedInputLayout::new(&graphics.input_layout)?;
        let render_targets = render_target_formats(&graphics.render_target_formats)?;
        let topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE(graphics.primitive_topology_type);
        let samples = DXGI_SAMPLE_DESC {
            Count: graphics.sample_desc.count,
            Quality: graphics.sample_desc.quality,
        };
        let flags = D3D12_PIPELINE_STATE_FLAGS(source.flags as i32);
        let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            VS: shader_bytecode(shaders.vertex),
            PS: optional_shader_bytecode(shaders.pixel),
            DS: optional_shader_bytecode(shaders.domain),
            HS: optional_shader_bytecode(shaders.hull),
            BlendState: host_blend(&graphics.blend, render_targets.NumRenderTargets),
            SampleMask: graphics.sample_mask,
            RasterizerState: host_rasterizer(graphics.rasterizer),
            DepthStencilState: host_depth_stencil(graphics.depth_stencil),
            InputLayout: input_layout.desc(),
            IBStripCutValue: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE(graphics.index_buffer_strip_cut),
            PrimitiveTopologyType: topology,
            NumRenderTargets: render_targets.NumRenderTargets,
            RTVFormats: render_targets.RTFormats,
            DSVFormat: DXGI_FORMAT(graphics.depth_stencil_format),
            SampleDesc: samples,
            NodeMask: source.node_mask,
            Flags: flags,
            ..Default::default()
        };
        Ok(Self {
            desc,
            input_layout,
            render_targets,
            _source: PhantomData,
        })
    }

    fn attach_root(&mut self, root: &HostRootSignature) {
        // Refresh pointers only after every owned allocation is in its final
        // location. The allocations stay alive in these fields through the call.
        self.desc.InputLayout = self.input_layout.desc();
        self.desc.NumRenderTargets = self.render_targets.NumRenderTargets;
        self.desc.RTVFormats = self.render_targets.RTFormats;
        // SAFETY: this copies the borrowed COM pointer without taking an
        // additional reference. D3D12 pipeline descriptors never release this
        // field, `root` lives through the call, and the created wrapper retains
        // its own reference to the same root signature.
        self.desc.pRootSignature = unsafe { std::mem::transmute_copy(root.raw()) };
    }
}

/// A host compute description tied to the lifetime of its source bytecode.
struct ComputePipelineDesc<'a> {
    desc: D3D12_COMPUTE_PIPELINE_STATE_DESC,
    _source: PhantomData<&'a PipelineStateDesc>,
}

impl<'a> ComputePipelineDesc<'a> {
    fn new(source: &'a PipelineStateDesc) -> HostResult<Self> {
        validate_common(source)?;
        if source.graphics.is_some() {
            return Err(HostError::ValidationFailed(
                "compute pipeline must not carry graphics state",
            ));
        }
        reject_unsupported_shaders(&source.shaders)?;
        let mut compute = None;
        for shader in &source.shaders {
            if shader.kind != ShaderKind::Compute {
                return Err(HostError::ValidationFailed(
                    "compute pipeline accepts only a compute shader",
                ));
            }
            if compute.is_some() {
                return Err(HostError::ValidationFailed(
                    "compute pipeline has duplicate compute shaders",
                ));
            }
            validate_bytecode(shader)?;
            compute = Some(shader);
        }
        let compute = compute.ok_or(HostError::ValidationFailed(
            "compute pipeline has no compute shader",
        ))?;
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            CS: shader_bytecode(compute),
            NodeMask: source.node_mask,
            Flags: D3D12_PIPELINE_STATE_FLAGS(source.flags as i32),
            ..Default::default()
        };
        Ok(Self {
            desc,
            _source: PhantomData,
        })
    }

    fn attach_root(&mut self, root: &HostRootSignature) {
        // SAFETY: this copies the borrowed COM pointer without taking an
        // additional reference. D3D12 pipeline descriptors never release this
        // field, `root` lives through the call, and the created wrapper retains
        // its own reference to the same root signature.
        self.desc.pRootSignature = unsafe { std::mem::transmute_copy(root.raw()) };
    }
}

fn validate_common(source: &PipelineStateDesc) -> HostResult<()> {
    if source.stream_output {
        return Err(HostError::UnsupportedStreamOutput);
    }
    if source.node_mask != 0 && !source.node_mask.is_power_of_two() {
        return Err(HostError::Unsupported(
            "host pipelines support at most one creation node",
        ));
    }
    if source.flags & !KNOWN_PIPELINE_FLAGS != 0 {
        return Err(HostError::ValidationFailed("unknown pipeline-state flags"));
    }
    Ok(())
}

fn reject_unsupported_shaders(shaders: &[Shader]) -> HostResult<()> {
    for shader in shaders {
        match shader.kind {
            ShaderKind::Geometry => return Err(HostError::UnsupportedGeometryShader),
            ShaderKind::Amplification | ShaderKind::Mesh => {
                return Err(HostError::Unsupported(
                    "amplification and mesh shaders require pipeline-state streams",
                ));
            }
            ShaderKind::Vertex
            | ShaderKind::Pixel
            | ShaderKind::Hull
            | ShaderKind::Domain
            | ShaderKind::Compute => {}
        }
    }
    Ok(())
}

struct GraphicsShaders<'a> {
    vertex: &'a Shader,
    pixel: Option<&'a Shader>,
    hull: Option<&'a Shader>,
    domain: Option<&'a Shader>,
}

fn graphics_shaders(source: &PipelineStateDesc) -> HostResult<GraphicsShaders<'_>> {
    for shader in &source.shaders {
        if !matches!(
            shader.kind,
            ShaderKind::Vertex | ShaderKind::Pixel | ShaderKind::Hull | ShaderKind::Domain
        ) {
            return Err(HostError::ValidationFailed(
                "graphics pipeline contains a non-graphics shader",
            ));
        }
    }
    let shaders = GraphicsShaders {
        vertex: shader_of_kind(source, ShaderKind::Vertex)?.ok_or(HostError::ValidationFailed(
            "graphics pipeline has no vertex shader",
        ))?,
        pixel: shader_of_kind(source, ShaderKind::Pixel)?,
        hull: shader_of_kind(source, ShaderKind::Hull)?,
        domain: shader_of_kind(source, ShaderKind::Domain)?,
    };
    if shaders.hull.is_some() != shaders.domain.is_some() {
        return Err(HostError::ValidationFailed(
            "hull and domain shaders must be supplied together",
        ));
    }
    Ok(shaders)
}

fn shader_of_kind(source: &PipelineStateDesc, wanted: ShaderKind) -> HostResult<Option<&Shader>> {
    let mut found = None;
    for shader in &source.shaders {
        if shader.kind == wanted {
            if found.is_some() {
                return Err(HostError::ValidationFailed(
                    "graphics pipeline has duplicate shader stages",
                ));
            }
            validate_bytecode(shader)?;
            found = Some(shader);
        }
    }
    Ok(found)
}

fn validate_bytecode(shader: &Shader) -> HostResult<()> {
    if shader.bytecode.is_empty() {
        return Err(HostError::ValidationFailed("shader bytecode is empty"));
    }
    Ok(())
}

fn shader_bytecode(shader: &Shader) -> D3D12_SHADER_BYTECODE {
    D3D12_SHADER_BYTECODE {
        pShaderBytecode: shader.bytecode.as_ptr().cast::<c_void>(),
        BytecodeLength: shader.bytecode.len(),
    }
}

fn optional_shader_bytecode(shader: Option<&Shader>) -> D3D12_SHADER_BYTECODE {
    shader.map_or_else(D3D12_SHADER_BYTECODE::default, shader_bytecode)
}

fn validate_graphics_state(graphics: &GraphicsStateDesc, has_hull: bool) -> HostResult<()> {
    validate_samples(graphics.sample_desc)?;
    if !(1..=4).contains(&graphics.primitive_topology_type) {
        return Err(HostError::ValidationFailed(
            "graphics pipeline topology type is invalid",
        ));
    }
    if graphics.primitive_topology_type == 4 && !has_hull {
        return Err(HostError::ValidationFailed(
            "patch topology requires a hull shader",
        ));
    }
    if has_hull && graphics.primitive_topology_type != 4 {
        return Err(HostError::ValidationFailed(
            "hull shader requires patch topology",
        ));
    }
    if !(0..=2).contains(&graphics.index_buffer_strip_cut) {
        return Err(HostError::ValidationFailed(
            "index-buffer strip-cut value is invalid",
        ));
    }
    validate_rasterizer(graphics.rasterizer, graphics)?;
    validate_depth_stencil(graphics.depth_stencil, graphics.depth_stencil_format)?;
    let targets = render_target_formats(&graphics.render_target_formats)?;
    validate_blend(&graphics.blend, &targets)?;
    if graphics.blend.alpha_to_coverage_enable && graphics.sample_desc.count == 1 {
        return Err(HostError::ValidationFailed(
            "alpha-to-coverage requires multisampling",
        ));
    }
    Ok(())
}

fn validate_samples(samples: crate::pipeline::SampleDesc) -> HostResult<()> {
    if samples.count == 0
        || !samples.count.is_power_of_two()
        || samples.count > 16
        || (samples.count == 1 && samples.quality != 0)
    {
        return Err(HostError::ValidationFailed(
            "invalid MSAA sample description",
        ));
    }
    Ok(())
}

fn validate_rasterizer(rasterizer: RasterizerDesc, graphics: &GraphicsStateDesc) -> HostResult<()> {
    if !matches!(rasterizer.fill_mode, 2 | 3) {
        return Err(HostError::ValidationFailed("invalid fill mode"));
    }
    if !(1..=3).contains(&rasterizer.cull_mode) {
        return Err(HostError::ValidationFailed("invalid cull mode"));
    }
    if !rasterizer.depth_bias_clamp.is_finite() || !rasterizer.slope_scaled_depth_bias.is_finite() {
        return Err(HostError::ValidationFailed(
            "rasterizer depth-bias values must be finite",
        ));
    }
    if !(0..=1).contains(&rasterizer.conservative_raster) {
        return Err(HostError::ValidationFailed(
            "invalid conservative-rasterization mode",
        ));
    }
    if rasterizer.forced_sample_count != 0
        && (!rasterizer.forced_sample_count.is_power_of_two()
            || rasterizer.forced_sample_count > 16)
    {
        return Err(HostError::ValidationFailed("invalid forced sample count"));
    }
    if graphics.sample_desc.count == 1 && rasterizer.multisample_enable {
        return Err(HostError::ValidationFailed(
            "multisample rasterization requires multiple samples",
        ));
    }
    if rasterizer.antialiased_line_enable
        && (!rasterizer.multisample_enable || graphics.primitive_topology_type != 2)
    {
        return Err(HostError::ValidationFailed(
            "antialiased lines require multisampled line topology",
        ));
    }
    Ok(())
}

fn validate_depth_stencil(depth: DepthStencilDesc, format: i32) -> HostResult<()> {
    if !matches!(depth.depth_write_mask, 0 | 1) {
        return Err(HostError::ValidationFailed("invalid depth write mask"));
    }
    validate_comparison(depth.depth_func)?;
    validate_stencil_face(depth.front_face)?;
    validate_stencil_face(depth.back_face)?;
    let depth_format = match format {
        0 => None,
        value if has_stencil(value) => Some(DepthFormat::DepthStencil),
        value if has_depth(value) => Some(DepthFormat::Depth),
        _ => {
            return Err(HostError::ValidationFailed("invalid depth-stencil format"));
        }
    };
    if depth.depth_enable && !depth_format.is_some_and(|kind| kind.has_depth()) {
        return Err(HostError::ValidationFailed(
            "depth testing requires a depth format",
        ));
    }
    if depth.stencil_enable && !depth_format.is_some_and(|kind| kind.has_stencil()) {
        return Err(HostError::ValidationFailed(
            "stencil testing requires a stencil format",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum DepthFormat {
    Depth,
    DepthStencil,
}

impl DepthFormat {
    const fn has_depth(self) -> bool {
        matches!(self, Self::Depth | Self::DepthStencil)
    }

    const fn has_stencil(self) -> bool {
        matches!(self, Self::DepthStencil)
    }
}

fn has_depth(format: i32) -> bool {
    [
        DXGI_FORMAT_D16_UNORM.0,
        DXGI_FORMAT_D24_UNORM_S8_UINT.0,
        DXGI_FORMAT_D32_FLOAT.0,
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT.0,
    ]
    .contains(&format)
}

fn has_stencil(format: i32) -> bool {
    format == DXGI_FORMAT_D24_UNORM_S8_UINT.0
}

fn validate_comparison(function: i32) -> HostResult<()> {
    if !(1..=8).contains(&function) {
        return Err(HostError::ValidationFailed(
            "invalid depth or stencil comparison function",
        ));
    }
    Ok(())
}

fn validate_stencil_face(face: StencilOpDesc) -> HostResult<()> {
    if !(1..=8).contains(&face.stencil_fail_op)
        || !(1..=8).contains(&face.stencil_depth_fail_op)
        || !(1..=8).contains(&face.stencil_pass_op)
    {
        return Err(HostError::ValidationFailed("invalid stencil operation"));
    }
    validate_comparison(face.stencil_func)
}

fn render_target_formats(formats: &[i32]) -> HostResult<D3D12_RT_FORMAT_ARRAY> {
    if formats.len() > 8 {
        return Err(HostError::ValidationFailed(
            "graphics pipeline has more than eight render targets",
        ));
    }
    let mut targets = D3D12_RT_FORMAT_ARRAY {
        NumRenderTargets: formats.len() as u32,
        ..Default::default()
    };
    for (slot, &format) in formats.iter().enumerate() {
        if format == DXGI_FORMAT_UNKNOWN.0 {
            return Err(HostError::ValidationFailed(
                "render-target format is unknown",
            ));
        }
        targets.RTFormats[slot] = DXGI_FORMAT(format);
    }
    Ok(targets)
}

fn validate_blend(blend: &BlendDesc, targets: &D3D12_RT_FORMAT_ARRAY) -> HostResult<()> {
    let active = if blend.independent_blend_enable {
        targets.NumRenderTargets as usize
    } else {
        usize::from(targets.NumRenderTargets != 0)
    };
    for (index, target) in blend.render_targets.iter().take(active).enumerate() {
        validate_render_target_blend(*target)?;
        if (target.blend_enable || target.logic_op_enable)
            && integer_render_target_format(targets.RTFormats[index].0)
        {
            return Err(HostError::ValidationFailed(
                "integer render targets cannot use blending or logic operations",
            ));
        }
    }
    Ok(())
}

fn validate_render_target_blend(target: RenderTargetBlendDesc) -> HostResult<()> {
    if target.blend_enable && target.logic_op_enable {
        return Err(HostError::ValidationFailed(
            "render-target blending and logic operations are mutually exclusive",
        ));
    }
    if !valid_blend(target.src_blend)
        || !valid_blend(target.dest_blend)
        || !valid_blend(target.src_blend_alpha)
        || !valid_blend(target.dest_blend_alpha)
    {
        return Err(HostError::ValidationFailed("invalid blend factor"));
    }
    if !(1..=5).contains(&target.blend_op) || !(1..=5).contains(&target.blend_op_alpha) {
        return Err(HostError::ValidationFailed("invalid blend operation"));
    }
    if !(0..=15).contains(&target.logic_op) {
        return Err(HostError::ValidationFailed("invalid logic operation"));
    }
    if target.logic_op_enable && target.logic_op == 4 {
        return Err(HostError::ValidationFailed(
            "enabled logic operation cannot be NOOP",
        ));
    }
    if target.render_target_write_mask > 15 {
        return Err(HostError::ValidationFailed(
            "invalid render-target write mask",
        ));
    }
    Ok(())
}

fn valid_blend(value: i32) -> bool {
    matches!(value, 1..=11 | 14 | 15 | 18..=21)
}

fn integer_render_target_format(format: i32) -> bool {
    [
        DXGI_FORMAT_R32G32B32A32_UINT.0,
        DXGI_FORMAT_R32G32B32A32_SINT.0,
        DXGI_FORMAT_R32G32B32_UINT.0,
        DXGI_FORMAT_R32G32B32_SINT.0,
        DXGI_FORMAT_R16G16B16A16_UINT.0,
        DXGI_FORMAT_R16G16B16A16_SINT.0,
        DXGI_FORMAT_R32G32_UINT.0,
        DXGI_FORMAT_R32G32_SINT.0,
        DXGI_FORMAT_R10G10B10A2_UINT.0,
        DXGI_FORMAT_R8G8B8A8_UINT.0,
        DXGI_FORMAT_R8G8B8A8_SINT.0,
        DXGI_FORMAT_R16G16_UINT.0,
        DXGI_FORMAT_R16G16_SINT.0,
        DXGI_FORMAT_R32_UINT.0,
        DXGI_FORMAT_R32_SINT.0,
        DXGI_FORMAT_R8G8_UINT.0,
        DXGI_FORMAT_R8G8_SINT.0,
        DXGI_FORMAT_R16_UINT.0,
        DXGI_FORMAT_R16_SINT.0,
        DXGI_FORMAT_R8_UINT.0,
        DXGI_FORMAT_R8_SINT.0,
    ]
    .contains(&format)
}

fn validate_input_element(element: &InputElementDesc) -> HostResult<()> {
    if element.semantic_name.is_empty() {
        return Err(HostError::ValidationFailed("input semantic name is empty"));
    }
    if element.format == DXGI_FORMAT_UNKNOWN.0 {
        return Err(HostError::ValidationFailed(
            "input-element format is unknown",
        ));
    }
    if element.input_slot >= 32 {
        return Err(HostError::ValidationFailed("input slot is out of range"));
    }
    match element.input_slot_class {
        0 if element.instance_data_step_rate != 0 => {
            return Err(HostError::ValidationFailed(
                "per-vertex input elements must have zero instance step rate",
            ));
        }
        1 if element.instance_data_step_rate == 0 => {
            return Err(HostError::ValidationFailed(
                "per-instance input elements require a nonzero step rate",
            ));
        }
        0 | 1 => {}
        _ => {
            return Err(HostError::ValidationFailed(
                "invalid input-slot classification",
            ));
        }
    }
    Ok(())
}

fn host_blend(source: &BlendDesc, count: u32) -> D3D12_BLEND_DESC {
    let mut blend = D3D12_BLEND_DESC {
        AlphaToCoverageEnable: source.alpha_to_coverage_enable.into(),
        IndependentBlendEnable: source.independent_blend_enable.into(),
        // D3D12's zero-initialized blend entries contain invalid operator
        // values, including for render targets the shader does not write.
        RenderTarget: std::array::from_fn(|_| {
            host_render_target_blend(RenderTargetBlendDesc::default())
        }),
    };
    let active = if source.independent_blend_enable {
        count as usize
    } else {
        usize::from(count != 0)
    };
    for (slot, target) in source.render_targets.iter().take(active).enumerate() {
        blend.RenderTarget[slot] = host_render_target_blend(*target);
    }
    blend
}

fn host_render_target_blend(source: RenderTargetBlendDesc) -> D3D12_RENDER_TARGET_BLEND_DESC {
    D3D12_RENDER_TARGET_BLEND_DESC {
        BlendEnable: source.blend_enable.into(),
        LogicOpEnable: source.logic_op_enable.into(),
        SrcBlend: D3D12_BLEND(source.src_blend),
        DestBlend: D3D12_BLEND(source.dest_blend),
        BlendOp: D3D12_BLEND_OP(source.blend_op),
        SrcBlendAlpha: D3D12_BLEND(source.src_blend_alpha),
        DestBlendAlpha: D3D12_BLEND(source.dest_blend_alpha),
        BlendOpAlpha: D3D12_BLEND_OP(source.blend_op_alpha),
        LogicOp: D3D12_LOGIC_OP(source.logic_op),
        RenderTargetWriteMask: source.render_target_write_mask,
    }
}

fn host_rasterizer(source: RasterizerDesc) -> D3D12_RASTERIZER_DESC {
    D3D12_RASTERIZER_DESC {
        FillMode: D3D12_FILL_MODE(source.fill_mode),
        CullMode: D3D12_CULL_MODE(source.cull_mode),
        FrontCounterClockwise: source.front_counter_clockwise.into(),
        DepthBias: source.depth_bias,
        DepthBiasClamp: source.depth_bias_clamp,
        SlopeScaledDepthBias: source.slope_scaled_depth_bias,
        DepthClipEnable: source.depth_clip_enable.into(),
        MultisampleEnable: source.multisample_enable.into(),
        AntialiasedLineEnable: source.antialiased_line_enable.into(),
        ForcedSampleCount: source.forced_sample_count,
        ConservativeRaster: D3D12_CONSERVATIVE_RASTERIZATION_MODE(source.conservative_raster),
    }
}

fn host_stencil_face(source: StencilOpDesc) -> D3D12_DEPTH_STENCILOP_DESC {
    D3D12_DEPTH_STENCILOP_DESC {
        StencilFailOp: D3D12_STENCIL_OP(source.stencil_fail_op),
        StencilDepthFailOp: D3D12_STENCIL_OP(source.stencil_depth_fail_op),
        StencilPassOp: D3D12_STENCIL_OP(source.stencil_pass_op),
        StencilFunc: D3D12_COMPARISON_FUNC(source.stencil_func),
    }
}

fn host_depth_stencil(source: DepthStencilDesc) -> D3D12_DEPTH_STENCIL_DESC {
    D3D12_DEPTH_STENCIL_DESC {
        DepthEnable: source.depth_enable.into(),
        DepthWriteMask: D3D12_DEPTH_WRITE_MASK(source.depth_write_mask),
        DepthFunc: D3D12_COMPARISON_FUNC(source.depth_func),
        StencilEnable: source.stencil_enable.into(),
        StencilReadMask: source.stencil_read_mask,
        StencilWriteMask: source.stencil_write_mask,
        FrontFace: host_stencil_face(source.front_face),
        BackFace: host_stencil_face(source.back_face),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::SampleDesc;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;

    fn shader(kind: ShaderKind, tag: u8) -> Shader {
        Shader {
            kind,
            // Synthetic bytes for pointer/lifetime conversion tests only. They
            // are never submitted to D3D12.
            bytecode: vec![tag; 16],
        }
    }

    fn graphics_desc() -> PipelineStateDesc {
        PipelineStateDesc {
            shaders: vec![shader(ShaderKind::Vertex, 1), shader(ShaderKind::Pixel, 2)],
            graphics: Some(GraphicsStateDesc::default()),
            ..Default::default()
        }
    }

    #[test]
    fn graphics_conversion_keeps_nested_input_layout_and_formats_alive() {
        let mut source = graphics_desc();
        let graphics = source.graphics.as_mut().unwrap();
        graphics.input_layout.push(InputElementDesc {
            semantic_name: "POSITION".into(),
            semantic_index: 0,
            format: DXGI_FORMAT_R8G8B8A8_UNORM.0,
            input_slot: 3,
            aligned_byte_offset: 12,
            input_slot_class: 0,
            instance_data_step_rate: 0,
        });
        graphics.render_target_formats = vec![DXGI_FORMAT_R8G8B8A8_UNORM.0];
        let prepared = GraphicsPipelineDesc::new(&source).unwrap();

        assert_eq!(
            prepared.desc.VS.pShaderBytecode,
            source.shaders[0].bytecode.as_ptr().cast()
        );
        assert_eq!(prepared.desc.VS.BytecodeLength, 16);
        assert_eq!(
            prepared.desc.PS.pShaderBytecode,
            source.shaders[1].bytecode.as_ptr().cast()
        );
        assert_eq!(prepared.desc.NumRenderTargets, 1);
        assert_eq!(prepared.desc.RTVFormats[0], DXGI_FORMAT_R8G8B8A8_UNORM);
        assert_eq!(prepared.render_targets.NumRenderTargets, 1);
        assert_eq!(
            prepared.render_targets.RTFormats[0],
            DXGI_FORMAT_R8G8B8A8_UNORM
        );
        assert_eq!(prepared.desc.InputLayout.NumElements, 1);
        assert_eq!(
            prepared.desc.InputLayout.pInputElementDescs,
            prepared.input_layout.elements.as_ptr()
        );
        assert_eq!(prepared.input_layout._names[0].as_bytes(), b"POSITION");
        assert_eq!(prepared.input_layout.elements[0].InputSlot, 3);
        assert_eq!(
            prepared.input_layout.elements[0].SemanticName,
            PCSTR(prepared.input_layout._names[0].as_ptr().cast())
        );
    }

    #[test]
    fn compute_conversion_uses_only_explicit_compute_bytecode() {
        let source = PipelineStateDesc {
            shaders: vec![shader(ShaderKind::Compute, 7)],
            node_mask: 2,
            flags: 4,
            ..Default::default()
        };
        let prepared = ComputePipelineDesc::new(&source).unwrap();
        assert_eq!(
            prepared.desc.CS.pShaderBytecode,
            source.shaders[0].bytecode.as_ptr().cast()
        );
        assert_eq!(prepared.desc.CS.BytecodeLength, 16);
        assert_eq!(prepared.desc.NodeMask, 2);
        assert_eq!(prepared.desc.Flags, D3D12_PIPELINE_STATE_FLAGS(4));
    }

    #[test]
    fn stream_output_and_geometry_shaders_are_typed_errors() {
        let mut source = graphics_desc();
        source.stream_output = true;
        assert!(matches!(
            GraphicsPipelineDesc::new(&source),
            Err(HostError::UnsupportedStreamOutput)
        ));

        let mut source = graphics_desc();
        source.shaders.push(shader(ShaderKind::Geometry, 3));
        assert!(matches!(
            GraphicsPipelineDesc::new(&source),
            Err(HostError::UnsupportedGeometryShader)
        ));
    }

    #[test]
    fn shader_stage_contracts_are_checked_before_conversion() {
        let mut source = graphics_desc();
        source.shaders.push(shader(ShaderKind::Vertex, 4));
        assert!(GraphicsPipelineDesc::new(&source).is_err());

        let mut source = graphics_desc();
        source
            .shaders
            .retain(|shader| shader.kind != ShaderKind::Vertex);
        assert!(GraphicsPipelineDesc::new(&source).is_err());

        let mut source = graphics_desc();
        source.shaders.push(shader(ShaderKind::Compute, 5));
        assert!(GraphicsPipelineDesc::new(&source).is_err());

        let mut source = graphics_desc();
        source.shaders.push(shader(ShaderKind::Hull, 6));
        assert!(GraphicsPipelineDesc::new(&source).is_err());

        let mut source = graphics_desc();
        source.shaders[0].bytecode.clear();
        assert!(GraphicsPipelineDesc::new(&source).is_err());

        let source = PipelineStateDesc {
            shaders: vec![shader(ShaderKind::Compute, 7)],
            graphics: Some(GraphicsStateDesc::default()),
            ..Default::default()
        };
        assert!(ComputePipelineDesc::new(&source).is_err());
    }

    #[test]
    fn rasterizer_and_render_target_contracts_are_checked() {
        let mut source = graphics_desc();
        source.graphics.as_mut().unwrap().rasterizer.fill_mode = 1;
        assert!(GraphicsPipelineDesc::new(&source).is_err());

        let mut source = graphics_desc();
        source.graphics.as_mut().unwrap().sample_desc = SampleDesc {
            count: 3,
            quality: 0,
        };
        assert!(GraphicsPipelineDesc::new(&source).is_err());

        let mut source = graphics_desc();
        let graphics = source.graphics.as_mut().unwrap();
        graphics.render_target_formats = vec![0];
        assert!(GraphicsPipelineDesc::new(&source).is_err());

        let mut source = graphics_desc();
        let graphics = source.graphics.as_mut().unwrap();
        graphics.render_target_formats = vec![DXGI_FORMAT_R32_UINT.0];
        graphics.blend.render_targets[0].blend_enable = true;
        assert!(GraphicsPipelineDesc::new(&source).is_err());

        let mut source = graphics_desc();
        source.graphics.as_mut().unwrap().render_target_formats = vec![0; 9];
        assert!(GraphicsPipelineDesc::new(&source).is_err());
    }

    #[test]
    fn depth_stencil_contracts_require_matching_formats() {
        let mut source = graphics_desc();
        source.graphics.as_mut().unwrap().depth_stencil.depth_enable = true;
        assert!(GraphicsPipelineDesc::new(&source).is_err());

        let mut source = graphics_desc();
        let graphics = source.graphics.as_mut().unwrap();
        graphics.depth_stencil_format = DXGI_FORMAT_D32_FLOAT.0;
        graphics.depth_stencil.stencil_enable = true;
        assert!(GraphicsPipelineDesc::new(&source).is_err());

        let mut source = graphics_desc();
        let graphics = source.graphics.as_mut().unwrap();
        graphics.depth_stencil_format = DXGI_FORMAT_D24_UNORM_S8_UINT.0;
        graphics.depth_stencil.depth_enable = true;
        graphics.depth_stencil.stencil_enable = true;
        assert!(GraphicsPipelineDesc::new(&source).is_ok());
    }

    #[test]
    fn input_layout_contracts_and_owned_names_are_checked() {
        let mut source = graphics_desc();
        let graphics = source.graphics.as_mut().unwrap();
        graphics.input_layout.push(InputElementDesc {
            semantic_name: "BAD\0NAME".into(),
            semantic_index: 0,
            format: DXGI_FORMAT_R8G8B8A8_UNORM.0,
            input_slot: 0,
            aligned_byte_offset: 0,
            input_slot_class: 0,
            instance_data_step_rate: 0,
        });
        assert!(GraphicsPipelineDesc::new(&source).is_err());

        let mut source = graphics_desc();
        let graphics = source.graphics.as_mut().unwrap();
        graphics.input_layout.push(InputElementDesc {
            semantic_name: "INSTANCE".into(),
            semantic_index: 0,
            format: DXGI_FORMAT_R8G8B8A8_UNORM.0,
            input_slot: 32,
            aligned_byte_offset: 0,
            input_slot_class: 1,
            instance_data_step_rate: 0,
        });
        assert!(GraphicsPipelineDesc::new(&source).is_err());
    }

    #[test]
    fn common_flags_and_multiple_nodes_are_rejected() {
        let mut source = graphics_desc();
        source.node_mask = 3;
        assert!(GraphicsPipelineDesc::new(&source).is_err());

        let mut source = graphics_desc();
        source.flags = 0x10;
        assert!(GraphicsPipelineDesc::new(&source).is_err());
    }

    #[test]
    fn unused_blend_entries_are_not_passed_as_invalid_state() {
        let mut blend = BlendDesc::default();
        blend.render_targets[7].src_blend = 99;
        blend.render_targets[7].render_target_write_mask = 255;
        let host = host_blend(&blend, 1);
        assert_eq!(
            host.RenderTarget[0],
            host_render_target_blend(blend.render_targets[0])
        );
        assert_eq!(host.RenderTarget[7].RenderTargetWriteMask, 15);
    }

    #[test]
    fn invalid_active_blend_state_is_rejected() {
        let mut source = graphics_desc();
        let graphics = source.graphics.as_mut().unwrap();
        graphics.render_target_formats = vec![DXGI_FORMAT_R8G8B8A8_UNORM.0];
        graphics.blend.render_targets[0].logic_op_enable = true;
        graphics.blend.render_targets[0].logic_op = 4;
        assert!(GraphicsPipelineDesc::new(&source).is_err());
    }

    #[test]
    fn depth_conversion_preserves_stencil_faces() {
        let mut source = DepthStencilDesc::default();
        source.front_face.stencil_func = 3;
        source.back_face.stencil_pass_op = 6;
        let host = host_depth_stencil(source);
        assert_eq!(host.FrontFace.StencilFunc, D3D12_COMPARISON_FUNC(3));
        assert_eq!(host.BackFace.StencilPassOp, D3D12_STENCIL_OP(6));
    }
}
