//! Descriptor heaps, views and renderer port #2's mark-based refresh.
//!
//! Contract ported from VIctory-7900XTX's `victory-gpu::descriptor` under
//! GPL-3.0-or-later. Records are CPU-side synthetic/test data; this module does
//! not create host descriptor heaps or GPU views.

use std::collections::BTreeSet;

use crate::error::{GpuError, Result};

pub const VIEW_DESCRIPTOR_SIZE: usize = 32;
pub const SAMPLER_DESCRIPTOR_SIZE: usize = 16;
pub const SHADER_VISIBLE: u32 = 1;
const MAX_HEAP_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeapKind {
    CbvSrvUav,
    Sampler,
}

impl HeapKind {
    pub const fn descriptor_size(self) -> usize {
        match self {
            Self::CbvSrvUav => VIEW_DESCRIPTOR_SIZE,
            Self::Sampler => SAMPLER_DESCRIPTOR_SIZE,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DescriptorRange {
    pub first: u32,
    pub count: u32,
    pub byte_offset: usize,
}

impl DescriptorRange {
    pub fn end(self) -> u64 {
        u64::from(self.first) + u64::from(self.count)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncPolicy {
    ScanAll,
    Marked { fallback_every: u32 },
}

#[derive(Debug)]
pub struct DescriptorHeap {
    kind: HeapKind,
    flags: u32,
    records: Vec<u8>,
    dirty: BTreeSet<u32>,
    generation: u64,
    fallback_counter: u32,
    policy: SyncPolicy,
}

impl DescriptorHeap {
    pub fn new(kind: HeapKind, count: u32, flags: u32, policy: SyncPolicy) -> Result<Self> {
        if count == 0 {
            return Err(GpuError::InvalidArgument("descriptor heap is empty"));
        }
        let bytes = usize::try_from(count)
            .ok()
            .and_then(|n| n.checked_mul(kind.descriptor_size()))
            .filter(|n| *n <= MAX_HEAP_BYTES)
            .ok_or(GpuError::OutOfMemory)?;
        if let SyncPolicy::Marked { fallback_every } = policy
            && fallback_every == 0
        {
            return Err(GpuError::InvalidArgument("fallback interval is zero"));
        }
        Ok(Self {
            kind,
            flags,
            records: vec![0; bytes],
            dirty: BTreeSet::new(),
            generation: 0,
            fallback_counter: 0,
            policy,
        })
    }

    pub const fn kind(&self) -> HeapKind {
        self.kind
    }

    pub const fn flags(&self) -> u32 {
        self.flags
    }

    pub const fn shader_visible(&self) -> bool {
        self.flags & SHADER_VISIBLE != 0
    }

    pub fn count(&self) -> u32 {
        (self.records.len() / self.kind.descriptor_size()) as u32
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub fn range(&self, first: u32, count: u32) -> Result<DescriptorRange> {
        let end = u64::from(first) + u64::from(count);
        if end > u64::from(self.count()) {
            return Err(GpuError::OutOfBounds);
        }
        Ok(DescriptorRange {
            first,
            count,
            byte_offset: (first as usize)
                .checked_mul(self.kind.descriptor_size())
                .ok_or(GpuError::OutOfBounds)?,
        })
    }

    pub fn read(&self, index: u32) -> Result<&[u8]> {
        let range = self.range(index, 1)?;
        let size = self.kind.descriptor_size();
        Ok(&self.records[range.byte_offset..range.byte_offset + size])
    }

    /// Writes a complete console descriptor. Partial writes are rejected: a
    /// host descriptor must never be assembled from different generations.
    pub fn write(&mut self, index: u32, bytes: &[u8]) -> Result<()> {
        let range = self.range(index, 1)?;
        if bytes.len() != self.kind.descriptor_size() {
            return Err(GpuError::InvalidArgument(
                "descriptor byte size does not match heap kind",
            ));
        }
        self.records[range.byte_offset..range.byte_offset + bytes.len()].copy_from_slice(bytes);
        self.dirty.insert(index);
        self.generation = self.generation.wrapping_add(1);
        Ok(())
    }

    /// Renderer port #2: a hooked store marks exactly the slot it wrote.
    pub fn mark_store(&mut self, index: u32) -> Result<()> {
        self.range(index, 1)?;
        self.dirty.insert(index);
        Ok(())
    }

    pub fn marked_count(&self) -> usize {
        self.dirty.len()
    }

    /// Produces host-mirror work in ascending slot order. With port #2 the
    /// fallback scan catches writers missed by hooks; without it every slot is
    /// scanned, as in the safe path.
    pub fn sync(&mut self) -> Result<Vec<(u32, Vec<u8>)>> {
        let scan = match self.policy {
            SyncPolicy::ScanAll => true,
            SyncPolicy::Marked { fallback_every } => {
                self.fallback_counter = self.fallback_counter.wrapping_add(1);
                self.fallback_counter.is_multiple_of(fallback_every)
            }
        };
        if scan {
            self.dirty.extend(0..self.count());
        }
        let size = self.kind.descriptor_size();
        let out = self
            .dirty
            .iter()
            .map(|&index| {
                let at = index as usize * size;
                (index, self.records[at..at + size].to_vec())
            })
            .collect();
        self.dirty.clear();
        Ok(out)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewKind {
    Raw,
    Structured { stride: u32 },
    Typed,
    Texture,
    Sampler,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View {
    pub heap: HeapKind,
    pub index: u32,
    pub kind: ViewKind,
}

impl View {
    pub fn validate(self, heap: &DescriptorHeap) -> Result<()> {
        if heap.kind() != self.heap {
            return Err(GpuError::InvalidArgument(
                "view kind does not match descriptor heap",
            ));
        }
        heap.range(self.index, 1)?;
        match (self.heap, self.kind) {
            (HeapKind::Sampler, ViewKind::Sampler) => {}
            (HeapKind::CbvSrvUav, ViewKind::Sampler) => {
                return Err(GpuError::InvalidArgument(
                    "CBV/SRV/UAV heap cannot hold a sampler",
                ));
            }
            (HeapKind::Sampler, _) => {
                return Err(GpuError::InvalidArgument(
                    "sampler heap holds only samplers",
                ));
            }
            (HeapKind::CbvSrvUav, ViewKind::Structured { stride })
                if stride == 0 || stride > 4096 =>
            {
                return Err(GpuError::InvalidArgument("invalid structured view stride"));
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_sizes_handles_and_partial_writes_are_checked() {
        let mut heap =
            DescriptorHeap::new(HeapKind::CbvSrvUav, 3, SHADER_VISIBLE, SyncPolicy::ScanAll)
                .unwrap();
        assert_eq!(heap.count(), 3);
        assert!(heap.shader_visible());
        assert_eq!(heap.range(2, 1).unwrap().byte_offset, 64);
        assert!(heap.range(3, 1).is_err());
        assert!(heap.write(0, &[0; 31]).is_err());
        heap.write(2, &[7; 32]).unwrap();
        assert_eq!(heap.read(2).unwrap(), &[7; 32]);
        assert!(DescriptorHeap::new(HeapKind::Sampler, 0, 0, SyncPolicy::ScanAll).is_err());
        assert!(
            DescriptorHeap::new(
                HeapKind::Sampler,
                1,
                0,
                SyncPolicy::Marked { fallback_every: 0 }
            )
            .is_err()
        );
    }

    #[test]
    fn marked_refresh_consumes_only_hooked_slots_until_fallback() {
        let mut heap = DescriptorHeap::new(
            HeapKind::CbvSrvUav,
            600_000,
            SHADER_VISIBLE,
            SyncPolicy::Marked { fallback_every: 3 },
        )
        .unwrap();
        heap.write(7, &[1; 32]).unwrap();
        heap.mark_store(11).unwrap();
        let first = heap.sync().unwrap();
        assert_eq!(first.iter().map(|x| x.0).collect::<Vec<_>>(), [7, 11]);
        assert_eq!(heap.marked_count(), 0);
        assert!(heap.sync().unwrap().is_empty());
        assert_eq!(heap.sync().unwrap().len(), 600_000);
        assert_eq!(heap.marked_count(), 0);
    }

    #[test]
    fn view_kinds_are_validated_against_the_heap() {
        let heap = DescriptorHeap::new(HeapKind::CbvSrvUav, 1, 0, SyncPolicy::ScanAll).unwrap();
        assert!(
            View {
                heap: HeapKind::CbvSrvUav,
                index: 0,
                kind: ViewKind::Raw
            }
            .validate(&heap)
            .is_ok()
        );
        assert!(
            View {
                heap: HeapKind::CbvSrvUav,
                index: 0,
                kind: ViewKind::Structured { stride: 0 }
            }
            .validate(&heap)
            .is_err()
        );
        assert!(
            View {
                heap: HeapKind::Sampler,
                index: 0,
                kind: ViewKind::Sampler
            }
            .validate(&heap)
            .is_err()
        );
        assert!(
            View {
                heap: HeapKind::CbvSrvUav,
                index: 0,
                kind: ViewKind::Sampler
            }
            .validate(&heap)
            .is_err()
        );
        assert!(
            View {
                heap: HeapKind::CbvSrvUav,
                index: 0,
                kind: ViewKind::Structured { stride: 4097 }
            }
            .validate(&heap)
            .is_err()
        );
    }
}
