//! Indirect argument layouts, record ordering and saturated work budget.
//!
//! Contract ported from VIctory-7900XTX's `victory-gpu::indirect` under
//! GPL-3.0-or-later. The reference clamps records in a GPU compute pass. This
//! crate performs the same bounds decisions on the CPU for testing and planning;
//! it does not execute an indirect command.

use crate::error::{GpuError, Result};

pub const WORK_BUDGET: u64 = 1 << 27;
const MAX_DRAW_VERTICES: u64 = 1 << 23;
const MAX_DRAW_INSTANCES: u64 = 1 << 26;
const MAX_DISPATCH_GROUPS: u64 = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgumentKind {
    Draw,
    DrawIndexed,
    Dispatch,
    MeshDispatch,
}

impl ArgumentKind {
    pub const fn minimum_stride(self) -> usize {
        match self {
            Self::Draw | Self::DrawIndexed => 20,
            Self::Dispatch | Self::MeshDispatch => 12,
        }
    }

    pub const fn is_draw(self) -> bool {
        matches!(self, Self::Draw | Self::DrawIndexed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArgumentRecord {
    pub vertex_or_index_count: u32,
    pub instance_count: u32,
    pub groups: [u32; 3],
}

impl ArgumentRecord {
    pub fn cost(self, kind: ArgumentKind) -> u64 {
        if kind.is_draw() {
            if u64::from(self.vertex_or_index_count) >= MAX_DRAW_VERTICES {
                return 0;
            }
            let count = u64::from(self.vertex_or_index_count);
            let instances = u64::from(self.instance_count).min(MAX_DRAW_INSTANCES / count.max(1));
            count.saturating_mul(instances)
        } else if kind == ArgumentKind::Dispatch {
            let [x, y, z] = self.groups.map(u64::from);
            if y != 0 && x > MAX_DISPATCH_GROUPS / y
                || z != 0 && x.saturating_mul(y) > MAX_DISPATCH_GROUPS / z
            {
                return 0;
            }
            x.saturating_mul(y).saturating_mul(z).saturating_mul(64)
        } else {
            let x = u64::from(self.groups[0]);
            let y = u64::from(self.groups[1]).min(1);
            let z = u64::from(self.groups[2]).min(1);
            if x > 65_535 {
                return 0;
            }
            x.min(65_535)
                .saturating_mul(y)
                .saturating_mul(z)
                .saturating_mul(128)
        }
    }

    /// Work that does not fit whole is made empty; the budget never wraps.
    pub fn clamp(self, kind: ArgumentKind, remaining: u64) -> (Self, u64) {
        let cost = self.cost(kind);
        if cost > remaining {
            let empty = Self {
                vertex_or_index_count: 0,
                instance_count: 0,
                groups: [0; 3],
            };
            (empty, remaining)
        } else {
            (self, remaining - cost)
        }
    }
}

#[derive(Debug, Clone)]
pub struct WorkBudget {
    remaining: u64,
    refused: u64,
}

impl WorkBudget {
    pub const fn new(limit: u64) -> Self {
        Self {
            remaining: limit,
            refused: 0,
        }
    }

    pub const fn remaining(&self) -> u64 {
        self.remaining
    }

    pub const fn refused(&self) -> u64 {
        self.refused
    }

    pub fn charge_in_record_order(&mut self, kind: ArgumentKind, record: ArgumentRecord) -> u64 {
        let cost = record.cost(kind);
        if cost > self.remaining {
            self.refused = self.refused.saturating_add(1);
            self.remaining
        } else {
            self.remaining -= cost;
            self.remaining
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArgumentLayout {
    pub kind: ArgumentKind,
    pub stride: u32,
    pub offset: u32,
    pub count_offset: Option<u32>,
}

impl ArgumentLayout {
    pub fn validate(self, memory_len: u64, records: u32) -> Result<u64> {
        if (self.stride as usize) < self.kind.minimum_stride() || !self.stride.is_multiple_of(4) {
            return Err(GpuError::InvalidArgument(
                "invalid indirect argument stride",
            ));
        }
        if !self.offset.is_multiple_of(4) {
            return Err(GpuError::InvalidArgument(
                "unaligned indirect argument offset",
            ));
        }
        if let Some(count) = self.count_offset {
            if !count.is_multiple_of(4) {
                return Err(GpuError::InvalidArgument("unaligned indirect count offset"));
            }
            if u64::from(count) + 4 > memory_len {
                return Err(GpuError::OutOfBounds);
            }
        }
        let last = u64::from(self.offset)
            .checked_add(
                u64::from(self.stride)
                    .checked_mul(u64::from(records))
                    .ok_or(GpuError::OutOfBounds)?,
            )
            .ok_or(GpuError::OutOfBounds)?;
        if last > u64::from(u32::MAX) || last > memory_len {
            return Err(GpuError::OutOfBounds);
        }
        Ok(last)
    }

    /// A count buffer can only reduce the requested record count.
    pub fn active_records(self, requested: u32, gpu_count: Option<u32>) -> u32 {
        gpu_count.map_or(requested, |count| requested.min(count))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_rejects_short_unaligned_and_wrapping_records() {
        let draw = ArgumentLayout {
            kind: ArgumentKind::Draw,
            stride: 20,
            offset: 0,
            count_offset: Some(64),
        };
        assert_eq!(draw.validate(80, 4).unwrap(), 80);
        assert_eq!(draw.active_records(4, Some(2)), 2);
        assert!(draw.validate(79, 4).is_err());
        assert!(
            ArgumentLayout { stride: 19, ..draw }
                .validate(100, 1)
                .is_err()
        );
        assert!(
            ArgumentLayout {
                stride: 20,
                offset: 2,
                ..draw
            }
            .validate(100, 1)
            .is_err()
        );
        assert!(
            ArgumentLayout {
                stride: 20,
                offset: u32::MAX - 3,
                ..draw
            }
            .validate(u64::MAX, 2)
            .is_err()
        );
        assert!(
            ArgumentLayout {
                kind: ArgumentKind::Dispatch,
                stride: 12,
                offset: 0,
                count_offset: None
            }
            .validate(12, 1)
            .is_ok()
        );
        assert!(draw.validate(67, 0).is_err());
        assert_eq!(draw.validate(68, 0).unwrap(), 0);
    }

    #[test]
    fn budget_is_charged_in_order_and_never_wraps() {
        let mut budget = WorkBudget::new(100);
        let first = ArgumentRecord {
            vertex_or_index_count: 40,
            instance_count: 1,
            groups: [0; 3],
        };
        let second = ArgumentRecord {
            vertex_or_index_count: 80,
            instance_count: 1,
            groups: [0; 3],
        };
        assert_eq!(budget.charge_in_record_order(ArgumentKind::Draw, first), 60);
        assert_eq!(
            budget.charge_in_record_order(ArgumentKind::Draw, second),
            60
        );
        assert_eq!(budget.refused(), 1);
        assert_eq!(budget.remaining(), 60);
    }

    #[test]
    fn garbage_arguments_are_empty_and_cost_nothing() {
        let garbage = ArgumentRecord {
            vertex_or_index_count: u32::MAX,
            instance_count: u32::MAX,
            groups: [u32::MAX; 3],
        };
        assert_eq!(garbage.cost(ArgumentKind::Draw), 0);
        assert_eq!(garbage.cost(ArgumentKind::Dispatch), 0);
        assert_eq!(garbage.cost(ArgumentKind::MeshDispatch), 0);
        let group = ArgumentRecord {
            vertex_or_index_count: 0,
            instance_count: 0,
            groups: [16, 2, 1],
        };
        assert_eq!(group.cost(ArgumentKind::Dispatch), 16 * 2 * 64);
        assert_eq!(group.cost(ArgumentKind::MeshDispatch), 16 * 128);
    }
}
