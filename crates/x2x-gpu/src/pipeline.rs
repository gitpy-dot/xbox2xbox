//! CPU-owned descriptions for explicit host D3D12 pipeline states.
//!
//! Shader entries contain host bytecode supplied by the caller. This module
//! does not translate console shaders, serialize root signatures, or touch a
//! D3D12 device. Numeric state values follow the host D3D12 definitions so a
//! later backend can validate them before a COM call.

/// The shader stage represented by explicitly supplied host bytecode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaderKind {
    Vertex,
    Pixel,
    Hull,
    Domain,
    Geometry,
    Compute,
    Amplification,
    Mesh,
}

/// One host shader program and its stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shader {
    pub kind: ShaderKind,
    pub bytecode: Vec<u8>,
}

/// Host blend factors and operators, stored as their D3D12 numeric values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderTargetBlendDesc {
    pub blend_enable: bool,
    pub logic_op_enable: bool,
    pub src_blend: i32,
    pub dest_blend: i32,
    pub blend_op: i32,
    pub src_blend_alpha: i32,
    pub dest_blend_alpha: i32,
    pub blend_op_alpha: i32,
    pub logic_op: i32,
    pub render_target_write_mask: u8,
}

impl Default for RenderTargetBlendDesc {
    fn default() -> Self {
        Self {
            blend_enable: false,
            logic_op_enable: false,
            src_blend: 2,
            dest_blend: 1,
            blend_op: 1,
            src_blend_alpha: 2,
            dest_blend_alpha: 1,
            blend_op_alpha: 1,
            logic_op: 4,
            render_target_write_mask: 15,
        }
    }
}

/// Host blend state for a graphics pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BlendDesc {
    pub alpha_to_coverage_enable: bool,
    pub independent_blend_enable: bool,
    pub render_targets: [RenderTargetBlendDesc; 8],
}

/// Host rasterizer state, using D3D12's numeric enum values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RasterizerDesc {
    pub fill_mode: i32,
    pub cull_mode: i32,
    pub front_counter_clockwise: bool,
    pub depth_bias: i32,
    pub depth_bias_clamp: f32,
    pub slope_scaled_depth_bias: f32,
    pub depth_clip_enable: bool,
    pub multisample_enable: bool,
    pub antialiased_line_enable: bool,
    pub forced_sample_count: u32,
    pub conservative_raster: i32,
}

impl Default for RasterizerDesc {
    fn default() -> Self {
        Self {
            fill_mode: 3,
            cull_mode: 3,
            front_counter_clockwise: false,
            depth_bias: 0,
            depth_bias_clamp: 0.0,
            slope_scaled_depth_bias: 0.0,
            depth_clip_enable: true,
            multisample_enable: false,
            antialiased_line_enable: false,
            forced_sample_count: 0,
            conservative_raster: 0,
        }
    }
}

/// Stencil operations for one face.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StencilOpDesc {
    pub stencil_fail_op: i32,
    pub stencil_depth_fail_op: i32,
    pub stencil_pass_op: i32,
    pub stencil_func: i32,
}

impl Default for StencilOpDesc {
    fn default() -> Self {
        Self {
            stencil_fail_op: 1,
            stencil_depth_fail_op: 1,
            stencil_pass_op: 1,
            stencil_func: 8,
        }
    }
}

/// Host depth-stencil state, using D3D12's numeric enum values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DepthStencilDesc {
    pub depth_enable: bool,
    pub depth_write_mask: i32,
    pub depth_func: i32,
    pub stencil_enable: bool,
    pub stencil_read_mask: u8,
    pub stencil_write_mask: u8,
    pub front_face: StencilOpDesc,
    pub back_face: StencilOpDesc,
}

impl Default for DepthStencilDesc {
    fn default() -> Self {
        Self {
            depth_enable: false,
            depth_write_mask: 0,
            depth_func: 2,
            stencil_enable: false,
            stencil_read_mask: u8::MAX,
            stencil_write_mask: u8::MAX,
            front_face: StencilOpDesc::default(),
            back_face: StencilOpDesc::default(),
        }
    }
}

/// One owned input-layout element.
///
/// `aligned_byte_offset` may be `D3D12_APPEND_ALIGNED_ELEMENT` (`u32::MAX`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputElementDesc {
    pub semantic_name: String,
    pub semantic_index: u32,
    pub format: i32,
    pub input_slot: u32,
    pub aligned_byte_offset: u32,
    pub input_slot_class: i32,
    pub instance_data_step_rate: u32,
}

/// Host MSAA sample description.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleDesc {
    pub count: u32,
    pub quality: u32,
}

impl Default for SampleDesc {
    fn default() -> Self {
        Self {
            count: 1,
            quality: 0,
        }
    }
}

/// The fixed-function state of a host graphics pipeline.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphicsStateDesc {
    pub blend: BlendDesc,
    pub sample_mask: u32,
    pub rasterizer: RasterizerDesc,
    pub depth_stencil: DepthStencilDesc,
    pub input_layout: Vec<InputElementDesc>,
    pub index_buffer_strip_cut: i32,
    pub primitive_topology_type: i32,
    /// At most eight entries. Every entry is used, so holes are rejected by
    /// the host backend rather than represented by an ambiguous count.
    pub render_target_formats: Vec<i32>,
    /// Zero is `DXGI_FORMAT_UNKNOWN` (no depth-stencil attachment).
    pub depth_stencil_format: i32,
    pub sample_desc: SampleDesc,
}

impl Default for GraphicsStateDesc {
    fn default() -> Self {
        Self {
            blend: BlendDesc::default(),
            sample_mask: u32::MAX,
            rasterizer: RasterizerDesc::default(),
            depth_stencil: DepthStencilDesc::default(),
            input_layout: Vec::new(),
            index_buffer_strip_cut: 0,
            primitive_topology_type: 3,
            render_target_formats: Vec::new(),
            depth_stencil_format: 0,
            sample_desc: SampleDesc::default(),
        }
    }
}

/// A complete CPU-owned pipeline-state description.
///
/// Graphics factories require `graphics: Some(...)`; compute factories require
/// it to be `None`. Root signatures are passed separately to the host factories
/// as already-created COM objects. Stream output is represented explicitly so
/// the backend can reject it with a typed error instead of silently dropping it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PipelineStateDesc {
    pub shaders: Vec<Shader>,
    pub graphics: Option<GraphicsStateDesc>,
    pub stream_output: bool,
    pub node_mask: u32,
    /// D3D12 pipeline-state flags: `NONE`, `TOOL_DEBUG`,
    /// `DYNAMIC_DEPTH_BIAS`, and `DYNAMIC_INDEX_BUFFER_STRIP_CUT`.
    pub flags: u32,
}
