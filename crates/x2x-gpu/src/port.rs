//! CPU contracts for renderer ports #1 and #2.
//!
//! Ported in contract from VIctory-7900XTX's `victory-gpu::{port,
//! port_descriptors}` under GPL-3.0-or-later. Port #1 in the reference is a
//! second view of the *same* mapped section exposed as a host heap. This module
//! models the alias/range identity only: it neither maps a Windows section nor
//! creates a D3D12 heap. Port #2 models six per-build store sites; actual hook
//! placement remains loader/title work and is intentionally absent here.

use crate::descriptor::DescriptorHeap;
use crate::error::{GpuError, Result};
use crate::title_memory::{ADDRESS_SPACE, PAGE_SIZE};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectionAlias {
    pub section: u64,
    pub base: u64,
    pub len: usize,
}

impl SectionAlias {
    pub fn new(section: u64, base: u64, len: usize) -> Result<Self> {
        if section == 0 {
            return Err(GpuError::InvalidArgument("invalid section identity"));
        }
        if len == 0 || !base.is_multiple_of(PAGE_SIZE as u64) || !len.is_multiple_of(PAGE_SIZE) {
            return Err(GpuError::InvalidArgument(
                "renderer port must cover aligned 64 KiB ranges",
            ));
        }
        let end = base.checked_add(len as u64).ok_or(GpuError::OutOfBounds)?;
        if base >= ADDRESS_SPACE || end > ADDRESS_SPACE {
            return Err(GpuError::OutOfBounds);
        }
        Ok(Self { section, base, len })
    }

    pub fn contains(&self, address: u64, len: usize) -> bool {
        let Some(end) = address.checked_add(len as u64) else {
            return false;
        };
        address >= self.base && end <= self.base + self.len as u64
    }

    /// Translation preserves bytes and identity: no upload/fill/compare copy is
    /// implied. A different section identity is never a valid alias.
    pub fn translate(&self, address: u64, len: usize, expected_section: u64) -> Result<usize> {
        if expected_section != self.section || !self.contains(address, len) {
            return Err(GpuError::InvalidArgument(
                "address is outside the shared section alias",
            ));
        }
        usize::try_from(address - self.base).map_err(|_| GpuError::OutOfBounds)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DescriptorStoreSite {
    /// Build-selected code location. Platform code treats it as an opaque id.
    pub code_site: u64,
    /// Console descriptor slot written by this site's record store.
    pub slot: u32,
}

#[derive(Debug, Clone)]
pub struct DescriptorPort {
    sites: Vec<DescriptorStoreSite>,
}

impl DescriptorPort {
    /// The reference's title port has six stores. Keep that contract explicit
    /// while still validating duplicate sites instead of silently accepting them.
    pub fn six(sites: [DescriptorStoreSite; 6]) -> Result<Self> {
        let mut seen = std::collections::BTreeSet::new();
        for site in sites {
            if site.code_site == 0 || !seen.insert(site.code_site) {
                return Err(GpuError::InvalidArgument(
                    "invalid or duplicate descriptor store site",
                ));
            }
        }
        Ok(Self {
            sites: sites.to_vec(),
        })
    }

    pub fn sites(&self) -> &[DescriptorStoreSite] {
        &self.sites
    }

    pub fn mark(&mut self, code_site: u64, heap: &mut DescriptorHeap) -> Result<u32> {
        let site = self
            .sites
            .iter()
            .find(|site| site.code_site == code_site)
            .ok_or(GpuError::InvalidArgument("unknown descriptor store site"))?;
        heap.mark_store(site.slot)?;
        Ok(site.slot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::SHADER_VISIBLE;

    #[test]
    fn port_one_is_an_aligned_identity_preserving_alias_not_a_heap() {
        let alias = SectionAlias::new(17, 0x1_0000, 2 * PAGE_SIZE).unwrap();
        assert_eq!(alias.translate(0x1_8000, 16, 17).unwrap(), 0x8000);
        assert!(alias.translate(0x1_8000, 16, 18).is_err());
        assert!(!alias.contains(0x8000, 1));
        assert!(!alias.contains(0x3_0000, 1));
        assert!(SectionAlias::new(1, 1, PAGE_SIZE).is_err());
        assert!(SectionAlias::new(1, u64::MAX - 1, PAGE_SIZE).is_err());
    }

    #[test]
    fn port_two_marks_only_the_six_known_stores() {
        let sites = [
            DescriptorStoreSite {
                code_site: 1,
                slot: 3,
            },
            DescriptorStoreSite {
                code_site: 2,
                slot: 4,
            },
            DescriptorStoreSite {
                code_site: 3,
                slot: 5,
            },
            DescriptorStoreSite {
                code_site: 4,
                slot: 6,
            },
            DescriptorStoreSite {
                code_site: 5,
                slot: 7,
            },
            DescriptorStoreSite {
                code_site: 6,
                slot: 8,
            },
        ];
        let mut port = DescriptorPort::six(sites).unwrap();
        let mut heap = crate::descriptor::DescriptorHeap::new(
            crate::descriptor::HeapKind::CbvSrvUav,
            10,
            SHADER_VISIBLE,
            crate::descriptor::SyncPolicy::Marked { fallback_every: 8 },
        )
        .unwrap();
        assert_eq!(port.mark(2, &mut heap).unwrap(), 4);
        assert!(port.mark(99, &mut heap).is_err());
        assert_eq!(heap.marked_count(), 1);
        assert_eq!(heap.sync().unwrap()[0].0, 4);
    }
}
