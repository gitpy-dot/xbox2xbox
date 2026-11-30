//! Serialization and owned host root signatures.

#![cfg(windows)]

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::{
    D3D_ROOT_SIGNATURE_VERSION_1_1, D3D12_DESCRIPTOR_RANGE_TYPE_CBV,
    D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER, D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
    D3D12_DESCRIPTOR_RANGE_TYPE_UAV, D3D12_DESCRIPTOR_RANGE1, D3D12_FILTER,
    D3D12_FILTER_ANISOTROPIC, D3D12_FILTER_MIN_MAG_MIP_LINEAR, D3D12_FILTER_MIN_MAG_MIP_POINT,
    D3D12_ROOT_DESCRIPTOR_TABLE1, D3D12_ROOT_DESCRIPTOR1,
    D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS, D3D12_ROOT_PARAMETER_TYPE_CBV,
    D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, D3D12_ROOT_PARAMETER_TYPE_SRV,
    D3D12_ROOT_PARAMETER_TYPE_UAV, D3D12_ROOT_PARAMETER1, D3D12_ROOT_PARAMETER1_0,
    D3D12_ROOT_SIGNATURE_DESC1, D3D12_ROOT_SIGNATURE_FLAGS, D3D12_SHADER_VISIBILITY,
    D3D12_STATIC_BORDER_COLOR_TRANSPARENT_BLACK, D3D12_STATIC_SAMPLER_DESC,
    D3D12_TEXTURE_ADDRESS_MODE, D3D12_VERSIONED_ROOT_SIGNATURE_DESC,
    D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0, D3D12SerializeVersionedRootSignature, ID3D12Device,
    ID3D12RootSignature,
};

use windows::core::Interface;

use crate::host::{HostError, HostResult};
use crate::root::{
    DescriptorRange, RangeKind, RootParameter, RootParameterKind, RootSignature, StaticSampler,
    StaticSamplerFilter,
};

/// Serializes a console root-signature description as a host D3D12 1.1 blob.
///
/// This calls only the driver-independent serialization API; it does not create
/// a device or touch a GPU.
pub fn serialize_root_signature(signature: &RootSignature) -> HostResult<Vec<u8>> {
    signature.validate()?;
    let ranges: Vec<Vec<D3D12_DESCRIPTOR_RANGE1>> = signature
        .parameters
        .iter()
        .map(|parameter| parameter.ranges.iter().map(descriptor_range).collect())
        .collect();
    let tables: Vec<D3D12_ROOT_DESCRIPTOR_TABLE1> = signature
        .parameters
        .iter()
        .zip(&ranges)
        .map(|(_, ranges)| D3D12_ROOT_DESCRIPTOR_TABLE1 {
            NumDescriptorRanges: ranges.len() as u32,
            pDescriptorRanges: ranges.as_ptr(),
        })
        .collect();
    let parameters: Vec<D3D12_ROOT_PARAMETER1> = signature
        .parameters
        .iter()
        .zip(&tables)
        .map(|(parameter, table)| root_parameter(parameter, table))
        .collect();
    let samplers: Vec<D3D12_STATIC_SAMPLER_DESC> =
        signature.samplers.iter().map(static_sampler).collect();
    let desc = D3D12_ROOT_SIGNATURE_DESC1 {
        NumParameters: parameters.len() as u32,
        pParameters: parameters.as_ptr(),
        NumStaticSamplers: samplers.len() as u32,
        pStaticSamplers: samplers.as_ptr(),
        Flags: D3D12_ROOT_SIGNATURE_FLAGS(signature.host_flags() as i32),
    };
    let versioned = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: desc },
    };
    let mut blob: Option<ID3DBlob> = None;
    let mut error: Option<ID3DBlob> = None;
    // SAFETY: all descriptor arrays remain alive and unchanged for the call,
    // and both optional output pointers are valid local `Option<ID3DBlob>`s.
    unsafe {
        D3D12SerializeVersionedRootSignature(&versioned, &mut blob, Some(&mut error))?;
    }
    let blob = blob.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: the COM blob owns the returned buffer until `blob` is dropped;
    // copying it into a `Vec` happens before that drop.
    let bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    Ok(bytes.to_vec())
}

/// An owned serialized root signature and its host COM object.
pub struct HostRootSignature {
    _device: ID3D12Device,
    blob: Vec<u8>,
    root: ID3D12RootSignature,
}

impl HostRootSignature {
    pub(crate) fn new(device: &ID3D12Device, signature: &RootSignature) -> HostResult<Self> {
        let blob = serialize_root_signature(signature)?;
        Self::from_blob(device, blob)
    }

    /// Creates a host root signature from an already serialized D3D12 blob.
    pub fn from_blob(device: &ID3D12Device, blob: Vec<u8>) -> HostResult<Self> {
        if blob.is_empty() {
            return Err(HostError::ValidationFailed("empty root signature blob"));
        }
        // SAFETY: `device` is live and `blob` remains alive for the synchronous
        // COM call, which copies the serialized signature into driver memory.
        let root = unsafe { device.CreateRootSignature(0, &blob)? };
        Ok(Self {
            _device: device.clone(),
            blob,
            root,
        })
    }

    /// Returns whether this root signature was created by `device`.
    pub(crate) fn is_from_device(&self, device: &ID3D12Device) -> bool {
        self._device.as_raw() == device.as_raw()
    }

    #[must_use]
    pub fn blob(&self) -> &[u8] {
        &self.blob
    }

    #[must_use]
    pub fn raw(&self) -> &ID3D12RootSignature {
        &self.root
    }
}

fn descriptor_range(range: &DescriptorRange) -> D3D12_DESCRIPTOR_RANGE1 {
    let range_type = match range.kind {
        RangeKind::Srv => D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        RangeKind::Uav => D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        RangeKind::Cbv => D3D12_DESCRIPTOR_RANGE_TYPE_CBV,
        RangeKind::Sampler => D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER,
    };
    D3D12_DESCRIPTOR_RANGE1 {
        RangeType: range_type,
        NumDescriptors: range.count,
        BaseShaderRegister: range.shader_register,
        RegisterSpace: range.register_space,
        Flags: Default::default(),
        OffsetInDescriptorsFromTableStart: range.offset_in_table,
    }
}

fn root_parameter(
    parameter: &RootParameter,
    table: &D3D12_ROOT_DESCRIPTOR_TABLE1,
) -> D3D12_ROOT_PARAMETER1 {
    let (parameter_type, anonymous) = match parameter.kind {
        RootParameterKind::DescriptorTable => (
            D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: *table,
            },
        ),
        RootParameterKind::Constants => (
            D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            D3D12_ROOT_PARAMETER1_0 {
                Constants: windows::Win32::Graphics::Direct3D12::D3D12_ROOT_CONSTANTS {
                    ShaderRegister: parameter.shader_register,
                    RegisterSpace: parameter.register_space,
                    Num32BitValues: parameter.constants,
                },
            },
        ),
        RootParameterKind::Cbv | RootParameterKind::Srv | RootParameterKind::Uav => {
            let parameter_type = match parameter.kind {
                RootParameterKind::Cbv => D3D12_ROOT_PARAMETER_TYPE_CBV,
                RootParameterKind::Srv => D3D12_ROOT_PARAMETER_TYPE_SRV,
                RootParameterKind::Uav => D3D12_ROOT_PARAMETER_TYPE_UAV,
                _ => unreachable!(),
            };
            (
                parameter_type,
                D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        ShaderRegister: parameter.shader_register,
                        RegisterSpace: parameter.register_space,
                        Flags: Default::default(),
                    },
                },
            )
        }
    };
    D3D12_ROOT_PARAMETER1 {
        ParameterType: parameter_type,
        Anonymous: anonymous,
        ShaderVisibility: D3D12_SHADER_VISIBILITY(parameter.visibility as i32),
    }
}

fn static_sampler(sampler: &StaticSampler) -> D3D12_STATIC_SAMPLER_DESC {
    let reduction = if sampler.comparison == 1 {
        D3D12_FILTER(0)
    } else {
        D3D12_FILTER(0x80)
    };
    let base = match sampler.filter {
        StaticSamplerFilter::MinMagMipPoint => D3D12_FILTER_MIN_MAG_MIP_POINT,
        StaticSamplerFilter::MinMagMipLinear => D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        StaticSamplerFilter::Anisotropic => D3D12_FILTER_ANISOTROPIC,
    };
    let filter = D3D12_FILTER(base.0 | reduction.0);
    D3D12_STATIC_SAMPLER_DESC {
        Filter: filter,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE(sampler.address_u as i32),
        AddressV: D3D12_TEXTURE_ADDRESS_MODE(sampler.address_v as i32),
        AddressW: D3D12_TEXTURE_ADDRESS_MODE(sampler.address_w as i32),
        MipLODBias: 0.0,
        MaxAnisotropy: u32::from(sampler.max_anisotropy),
        ComparisonFunc: windows::Win32::Graphics::Direct3D12::D3D12_COMPARISON_FUNC(
            sampler.comparison as i32,
        ),
        BorderColor: D3D12_STATIC_BORDER_COLOR_TRANSPARENT_BLACK,
        MinLOD: 0.0,
        MaxLOD: windows::Win32::Graphics::Direct3D12::D3D12_FLOAT32_MAX,
        ShaderRegister: sampler.shader_register,
        RegisterSpace: sampler.register_space,
        ShaderVisibility: D3D12_SHADER_VISIBILITY(sampler.visibility as i32),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::root::{DIRECT_CBV_SRV_UAV, DIRECT_SAMPLER};
    use windows::Win32::Graphics::Direct3D12::D3D12_COMPARISON_FUNC_NEVER;

    fn signature() -> RootSignature {
        RootSignature {
            version: 1,
            parameters: vec![
                RootParameter {
                    kind: RootParameterKind::Constants,
                    name: Some("globals".into()),
                    visibility: 5,
                    shader_register: 3,
                    register_space: 2,
                    ranges: Vec::new(),
                    constants: 4,
                },
                RootParameter {
                    kind: RootParameterKind::DescriptorTable,
                    name: Some("views".into()),
                    visibility: 7,
                    shader_register: 0,
                    register_space: 0,
                    ranges: vec![DescriptorRange {
                        kind: RangeKind::Srv,
                        shader_register: 1,
                        register_space: 0,
                        count: 3,
                        offset_in_table: 0,
                        heap: Some(0),
                    }],
                    constants: 0,
                },
            ],
            samplers: vec![StaticSampler {
                filter: StaticSamplerFilter::Anisotropic,
                address_u: 1,
                address_v: 1,
                address_w: 1,
                comparison: D3D12_COMPARISON_FUNC_NEVER.0 as u8,
                max_anisotropy: 8,
                shader_register: 2,
                register_space: 0,
                visibility: 5,
            }],
            flags: DIRECT_CBV_SRV_UAV | DIRECT_SAMPLER,
        }
    }

    #[test]
    fn serialization_is_deterministic_without_creating_a_device() {
        let first = serialize_root_signature(&signature()).unwrap();
        let second = serialize_root_signature(&signature()).unwrap();
        assert!(!first.is_empty());
        assert_eq!(first, second);
    }

    #[test]
    fn invalid_descriptions_fail_before_driver_serialization() {
        let mut invalid = signature();
        invalid.parameters[0].constants = 65;
        assert!(serialize_root_signature(&invalid).is_err());
        let mut invalid = signature();
        invalid.samplers[0].comparison = 0;
        assert!(serialize_root_signature(&invalid).is_err());
    }
}
