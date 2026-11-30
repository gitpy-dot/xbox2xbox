//! CPU-checkable root-signature descriptions and host-binding requirements.
//!
//! Contract ported from VIctory-7900XTX's `victory-gpu::root` under
//! GPL-3.0-or-later. The serialized host blob still belongs to D3D12; this
//! module only validates and normalizes the title's description.

use crate::error::{GpuError, Result};

pub const ALLOW_INPUT_ASSEMBLER: u32 = 0x01;
pub const DENY_VERTEX_SHADER: u32 = 0x02;
pub const DENY_HULL_SHADER: u32 = 0x04;
pub const DENY_DOMAIN_SHADER: u32 = 0x08;
pub const DENY_GEOMETRY_SHADER: u32 = 0x10;
pub const DENY_PIXEL_SHADER: u32 = 0x20;
pub const ALLOW_STREAM_OUTPUT: u32 = 0x40;
pub const LOCAL_ROOT_SIGNATURE: u32 = 0x80;
pub const DIRECT_CBV_SRV_UAV: u32 = 0x100;
pub const DIRECT_SAMPLER: u32 = 0x200;
const CONSOLE_FLAGS: u32 = 0xff00_0000;
const KNOWN_FLAGS: u32 = 0x3ff;
pub const ROOT_SIGNATURE_DESC_SIZE: usize = 40;
pub const VERSIONED_DESC_SIZE: usize = 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootParameterKind {
    DescriptorTable,
    Constants,
    Cbv,
    Srv,
    Uav,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeKind {
    Srv,
    Uav,
    Cbv,
    Sampler,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescriptorRange {
    pub kind: RangeKind,
    pub shader_register: u32,
    pub register_space: u32,
    pub count: u32,
    pub offset_in_table: u32,
    pub heap: Option<usize>,
}

impl DescriptorRange {
    pub const fn is_sampler(&self) -> bool {
        matches!(self.kind, RangeKind::Sampler)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootParameter {
    pub kind: RootParameterKind,
    pub name: Option<String>,
    pub visibility: u8,
    pub shader_register: u32,
    pub register_space: u32,
    pub ranges: Vec<DescriptorRange>,
    pub constants: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaticSamplerFilter {
    MinMagMipPoint,
    MinMagMipLinear,
    Anisotropic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticSampler {
    pub filter: StaticSamplerFilter,
    pub address_u: u8,
    pub address_v: u8,
    pub address_w: u8,
    pub comparison: u8,
    pub max_anisotropy: u8,
    pub shader_register: u32,
    pub register_space: u32,
    pub visibility: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootSignature {
    pub version: u32,
    pub parameters: Vec<RootParameter>,
    pub samplers: Vec<StaticSampler>,
    pub flags: u32,
}

impl RootSignature {
    pub fn validate(&self) -> Result<()> {
        if !(1..=2).contains(&self.version) {
            return Err(GpuError::InvalidArgument(
                "unsupported root signature version",
            ));
        }
        if self.flags & !KNOWN_FLAGS & !CONSOLE_FLAGS != 0 {
            return Err(GpuError::InvalidArgument("unknown root signature flags"));
        }
        if self.parameters.len() > 64 {
            return Err(GpuError::InvalidArgument("too many root parameters"));
        }
        if self.samplers.len() > 2032 {
            return Err(GpuError::InvalidArgument("too many static samplers"));
        }
        let mut names = std::collections::BTreeSet::new();
        for parameter in &self.parameters {
            if let Some(name) = &parameter.name
                && !names.insert(name.as_str())
            {
                return Err(GpuError::InvalidArgument("duplicate root parameter name"));
            }
            if parameter.visibility > 7 {
                return Err(GpuError::InvalidArgument("invalid root visibility"));
            }
            match parameter.kind {
                RootParameterKind::DescriptorTable => {
                    if parameter.ranges.is_empty() || parameter.ranges.len() > 16 {
                        return Err(GpuError::InvalidArgument(
                            "invalid descriptor table range count",
                        ));
                    }
                    let mut offset = 0;
                    for range in &parameter.ranges {
                        if range.count == 0 || range.heap.is_none() {
                            return Err(GpuError::InvalidArgument(
                                "unbound or empty descriptor range",
                            ));
                        }
                        if range.offset_in_table != offset {
                            return Err(GpuError::InvalidArgument(
                                "descriptor ranges overlap or have a gap",
                            ));
                        }
                        offset = offset
                            .checked_add(range.count)
                            .ok_or(GpuError::OutOfBounds)?;
                    }
                }
                RootParameterKind::Constants => {
                    if parameter.constants == 0
                        || parameter.constants > 64
                        || !parameter.ranges.is_empty()
                    {
                        return Err(GpuError::InvalidArgument("invalid root constants"));
                    }
                }
                _ => {
                    if parameter.constants != 0 {
                        return Err(GpuError::InvalidArgument(
                            "descriptor has a constants count",
                        ));
                    }
                }
            }
        }
        for sampler in &self.samplers {
            if sampler.visibility > 7 || sampler.visibility == 0 {
                return Err(GpuError::InvalidArgument(
                    "invalid static sampler visibility",
                ));
            }
            if !(1..=7).contains(&sampler.comparison) {
                return Err(GpuError::InvalidArgument(
                    "invalid sampler comparison function",
                ));
            }
            if sampler.filter == StaticSamplerFilter::Anisotropic
                && !(1..=16).contains(&sampler.max_anisotropy)
            {
                return Err(GpuError::InvalidArgument("invalid anisotropy"));
            }
            if sampler.address_u > 4 || sampler.address_v > 4 || sampler.address_w > 4 {
                return Err(GpuError::InvalidArgument("invalid sampler address mode"));
            }
        }
        Ok(())
    }

    pub const fn host_flags(&self) -> u32 {
        self.flags & !CONSOLE_FLAGS
    }

    /// D3D12 accepts range tables only when all of their heaps are directly
    /// indexed. Static samplers use the corresponding separate flag.
    pub fn binding_requirements(&self) -> Result<BindingRequirements> {
        self.validate()?;
        let mut cbv_srv_uav_tables = false;
        let mut sampler_ranges = false;
        for parameter in &self.parameters {
            if parameter.kind != RootParameterKind::DescriptorTable {
                continue;
            }
            for range in &parameter.ranges {
                if range.is_sampler() {
                    sampler_ranges = true;
                } else {
                    cbv_srv_uav_tables = true;
                }
            }
        }
        let required = (u32::from(cbv_srv_uav_tables) * DIRECT_CBV_SRV_UAV)
            | (u32::from(sampler_ranges) * DIRECT_SAMPLER);
        let flags = self.host_flags();
        if flags & required != required {
            return Err(GpuError::InvalidArgument(
                "direct descriptor indexing flag is missing",
            ));
        }
        Ok(BindingRequirements {
            cbv_srv_uav_heap: cbv_srv_uav_tables,
            sampler_heap: sampler_ranges,
            flags,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BindingRequirements {
    pub cbv_srv_uav_heap: bool,
    pub sampler_heap: bool,
    pub flags: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signature(flags: u32) -> RootSignature {
        RootSignature {
            version: 1,
            parameters: vec![RootParameter {
                kind: RootParameterKind::DescriptorTable,
                name: Some("views".into()),
                visibility: 7,
                shader_register: 0,
                register_space: 0,
                ranges: vec![
                    DescriptorRange {
                        kind: RangeKind::Srv,
                        shader_register: 0,
                        register_space: 0,
                        count: 2,
                        offset_in_table: 0,
                        heap: Some(0),
                    },
                    DescriptorRange {
                        kind: RangeKind::Sampler,
                        shader_register: 1,
                        register_space: 0,
                        count: 1,
                        offset_in_table: 2,
                        heap: Some(1),
                    },
                ],
                constants: 0,
            }],
            samplers: Vec::new(),
            flags,
        }
    }

    #[test]
    fn console_flags_are_removed_without_touching_host_flags() {
        let sig = signature(CONSOLE_FLAGS | KNOWN_FLAGS);
        assert_eq!(sig.host_flags(), KNOWN_FLAGS);
        let req = sig.binding_requirements().unwrap();
        assert!(req.cbv_srv_uav_heap && req.sampler_heap);

        let unknown_host_flag = signature(KNOWN_FLAGS | 0x400);
        assert!(unknown_host_flag.validate().is_err());
    }

    #[test]
    fn table_offsets_must_be_dense_and_bind_heaps() {
        let mut sig = signature(DIRECT_CBV_SRV_UAV | DIRECT_SAMPLER);
        sig.parameters[0].ranges[1].offset_in_table = 3;
        assert!(sig.validate().is_err());
        sig.parameters[0].ranges[1].offset_in_table = 2;
        sig.parameters[0].ranges[1].heap = None;
        assert!(sig.validate().is_err());
    }

    #[test]
    fn directly_indexed_requirements_are_not_invented() {
        let mut sig = signature(0);
        assert!(sig.binding_requirements().is_err());
        sig.flags = DIRECT_CBV_SRV_UAV;
        assert!(sig.binding_requirements().is_err());
        sig.flags |= DIRECT_SAMPLER;
        assert!(sig.binding_requirements().is_ok());
    }
}
