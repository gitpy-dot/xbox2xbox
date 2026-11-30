//! Sparse title memory by raw 40-bit console address.
//!
//! Contract ported from VIctory-7900XTX's `victory-gpu::memory` under
//! GPL-3.0-or-later. A directory entry covers 64 KiB. Unmapped reads are zero
//! and unmapped stores (including atomics) are dropped, matching the reference
//! GPU-view contract. No host allocation is mapped by this CPU model.

use std::collections::BTreeMap;

use crate::error::{GpuError, Result};

pub const PAGE_BITS: usize = 16;
pub const PAGE_SIZE: usize = 1 << PAGE_BITS;
pub const ADDRESS_SPACE: u64 = 1 << 40;
pub const DEFAULT_MAX_MAPPED_BYTES: usize = 256 * 1024 * 1024;
const MAX_FAULTS: usize = 4096;

#[derive(Debug, Clone)]
struct Page {
    bytes: Vec<u8>,
    dirty: bool,
}

#[derive(Debug)]
pub struct TitleMemory {
    pages: BTreeMap<u64, Page>,
    max_mapped_bytes: usize,
    faults: Vec<u64>,
}

impl TitleMemory {
    pub fn new() -> Self {
        Self::with_limit(DEFAULT_MAX_MAPPED_BYTES)
    }

    pub fn with_limit(max_mapped_bytes: usize) -> Self {
        Self {
            pages: BTreeMap::new(),
            max_mapped_bytes,
            faults: Vec::new(),
        }
    }

    pub fn mapped_pages(&self) -> usize {
        self.pages.len()
    }

    pub fn mapped_bytes(&self) -> usize {
        self.pages.len().saturating_mul(PAGE_SIZE)
    }

    pub fn faults(&self) -> &[u64] {
        &self.faults
    }

    fn page_base(address: u64) -> Result<u64> {
        if address >= ADDRESS_SPACE {
            return Err(GpuError::OutOfBounds);
        }
        Ok(address & !((PAGE_SIZE as u64) - 1))
    }

    fn span(address: u64, len: usize) -> Result<(u64, usize, usize)> {
        let base = Self::page_base(address)?;
        let within = usize::try_from(address - base).map_err(|_| GpuError::OutOfBounds)?;
        let end = within.checked_add(len).ok_or(GpuError::OutOfBounds)?;
        if end > PAGE_SIZE {
            return Err(GpuError::InvalidArgument(
                "title-memory access crosses a directory page",
            ));
        }
        Ok((base, within, len))
    }

    fn note_fault(&mut self, address: u64) {
        if self.faults.len() < MAX_FAULTS {
            self.faults.push(address);
        }
    }

    pub fn map_page(&mut self, base: u64) -> Result<()> {
        if !base.is_multiple_of(PAGE_SIZE as u64) {
            return Err(GpuError::InvalidArgument(
                "title-memory page is not aligned",
            ));
        }
        Self::page_base(base)?;
        if self.pages.contains_key(&base) {
            return Ok(());
        }
        if self
            .pages
            .len()
            .saturating_mul(PAGE_SIZE)
            .saturating_add(PAGE_SIZE)
            > self.max_mapped_bytes
        {
            return Err(GpuError::OutOfMemory);
        }
        self.pages.insert(
            base,
            Page {
                bytes: vec![0; PAGE_SIZE],
                dirty: false,
            },
        );
        Ok(())
    }

    pub fn unmap_page(&mut self, base: u64) -> Result<()> {
        Self::page_base(base)?;
        if !base.is_multiple_of(PAGE_SIZE as u64) {
            return Err(GpuError::InvalidArgument(
                "title-memory page is not aligned",
            ));
        }
        self.pages.remove(&base).ok_or(GpuError::OutOfBounds)?;
        Ok(())
    }

    pub fn load(&self, address: u64, len: usize) -> Result<Vec<u8>> {
        let (base, within, len) = Self::span(address, len)?;
        let Some(page) = self.pages.get(&base) else {
            return Ok(vec![0; len]);
        };
        Ok(page.bytes[within..within + len].to_vec())
    }

    pub fn store(&mut self, address: u64, bytes: &[u8]) -> Result<()> {
        let (base, within, len) = Self::span(address, bytes.len())?;
        let Some(page) = self.pages.get_mut(&base) else {
            self.note_fault(address);
            return Ok(());
        };
        page.bytes[within..within + len].copy_from_slice(bytes);
        page.dirty = true;
        Ok(())
    }

    pub fn load_u32(&self, address: u64) -> Result<u32> {
        let bytes = self.load(address, 4)?;
        Ok(u32::from_le_bytes(
            bytes
                .try_into()
                .map_err(|_| GpuError::Malformed("u32 length"))?,
        ))
    }

    pub fn store_u32(&mut self, address: u64, value: u32) -> Result<()> {
        self.store(address, &value.to_le_bytes())
    }

    /// Returns `None` for a dropped atomic on an unmapped page.
    pub fn atomic_add(&mut self, address: u64, value: u32) -> Result<Option<u32>> {
        let (base, within, len) = Self::span(address, 4)?;
        let Some(page) = self.pages.get_mut(&base) else {
            self.note_fault(address);
            return Ok(None);
        };
        let mut word = [0; 4];
        word.copy_from_slice(&page.bytes[within..within + len]);
        let before = u32::from_le_bytes(word);
        page.bytes[within..within + len].copy_from_slice(&before.wrapping_add(value).to_le_bytes());
        page.dirty = true;
        Ok(Some(before))
    }

    pub fn atomic_sub(&mut self, address: u64, value: u32) -> Result<Option<u32>> {
        self.atomic_add(address, value.wrapping_neg())
    }

    /// Dirty pages are handed to shadow-copy/relay in address order.
    pub fn take_dirty(&mut self) -> Vec<(u64, &[u8])> {
        self.pages
            .iter_mut()
            .filter_map(|(&base, page)| {
                if page.dirty {
                    page.dirty = false;
                    Some((base, page.bytes.as_slice()))
                } else {
                    None
                }
            })
            .collect()
    }

    pub fn clear_faults(&mut self) {
        self.faults.clear();
    }
}

impl Default for TitleMemory {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_is_sparse_and_missing_pages_follow_gpu_view_contract() {
        let mut memory = TitleMemory::with_limit(PAGE_SIZE);
        assert_eq!(memory.load(0x1234, 4).unwrap(), [0; 4]);
        memory.store(0x1234, &[1, 2]).unwrap();
        assert_eq!(memory.load(0x1234, 2).unwrap(), [0; 4][..2]);
        assert_eq!(memory.mapped_pages(), 0);
        assert_eq!(memory.faults(), &[0x1234]);
        assert_eq!(memory.atomic_add(0x1234, 9).unwrap(), None);
        memory.map_page(0).unwrap();
        memory.store(0x1234, &[1, 2]).unwrap();
        assert_eq!(memory.load(0x1234, 2).unwrap(), [1, 2]);
        assert!(memory.map_page(0x2000).is_err());
    }

    #[test]
    fn accesses_cannot_escape_40_bits_or_cross_page_boundaries() {
        let mut memory = TitleMemory::new();
        assert!(memory.load(ADDRESS_SPACE, 1).is_err());
        assert!(memory.load(PAGE_SIZE as u64 - 2, 4).is_err());
        assert!(memory.map_page(1).is_err());
    }

    #[test]
    fn atomics_wrap_and_dirty_pages_are_returned_in_address_order() {
        let mut memory = TitleMemory::new();
        memory.map_page(0).unwrap();
        memory.map_page(2 * PAGE_SIZE as u64).unwrap();
        memory.store_u32(0, u32::MAX).unwrap();
        assert_eq!(memory.atomic_add(0, 2).unwrap(), Some(u32::MAX));
        assert_eq!(memory.load_u32(0).unwrap(), 1);
        assert_eq!(memory.atomic_sub(0, 2).unwrap(), Some(1));
        assert_eq!(memory.load_u32(0).unwrap(), u32::MAX);
        memory.store_u32(2 * PAGE_SIZE as u64, 5).unwrap();
        let dirty = memory.take_dirty();
        assert_eq!(
            dirty.iter().map(|x| x.0).collect::<Vec<_>>(),
            [0, 2 * PAGE_SIZE as u64]
        );
        assert!(memory.take_dirty().is_empty());
    }
}
