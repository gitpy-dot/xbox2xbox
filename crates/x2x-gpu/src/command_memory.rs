//! Bounded command-list memory and per-recording generation handles.
//!
//! Contract ported in shape from VIctory-7900XTX's `victory-gpu::list` under
//! GPL-3.0-or-later. This is a deterministic CPU recorder, not a D3D12 list:
//! allocations are closed bounds rather than host allocators and pointers.

use crate::error::{GpuError, Result};

pub const MAX_COMMAND_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandHandle {
    pub memory: u64,
    pub generation: u64,
    pub offset: usize,
    pub len: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordedCommand {
    Draw,
    Dispatch,
    ExecuteIndirect,
    Barrier,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandRecord {
    pub handle: CommandHandle,
    pub command: RecordedCommand,
}

#[derive(Debug)]
pub struct CommandMemory {
    identity: u64,
    generation: u64,
    bytes: Vec<u8>,
    records: Vec<CommandRecord>,
}

impl CommandMemory {
    pub fn new(identity: u64) -> Self {
        Self {
            identity,
            generation: 1,
            bytes: Vec::new(),
            records: Vec::new(),
        }
    }

    pub const fn identity(&self) -> u64 {
        self.identity
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub fn records(&self) -> &[CommandRecord] {
        &self.records
    }

    pub fn append(&mut self, command: RecordedCommand, payload: &[u8]) -> Result<CommandHandle> {
        let offset = self.bytes.len();
        let len = payload.len();
        let end = offset.checked_add(len).ok_or(GpuError::OutOfBounds)?;
        if end > MAX_COMMAND_BYTES {
            return Err(GpuError::OutOfMemory);
        }
        let handle = CommandHandle {
            memory: self.identity,
            generation: self.generation,
            offset,
            len,
        };
        self.bytes.extend_from_slice(payload);
        self.records.push(CommandRecord { handle, command });
        Ok(handle)
    }

    pub fn payload(&self, handle: CommandHandle) -> Result<&[u8]> {
        if handle.memory != self.identity || handle.generation != self.generation {
            return Err(GpuError::InvalidArgument("stale command-memory handle"));
        }
        if !self.records.iter().any(|record| record.handle == handle) {
            return Err(GpuError::InvalidArgument("unknown command-memory handle"));
        }
        let end = handle
            .offset
            .checked_add(handle.len)
            .ok_or(GpuError::OutOfBounds)?;
        self.bytes
            .get(handle.offset..end)
            .ok_or(GpuError::OutOfBounds)
    }

    pub fn reset(&mut self) {
        self.bytes.clear();
        self.records.clear();
        self.generation = self.generation.wrapping_add(1);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSignature {
    pub stride: usize,
    pub arguments: usize,
    pub node_mask: u32,
}

impl CommandSignature {
    pub fn validate(&self) -> Result<()> {
        if self.stride < 4 || !self.stride.is_multiple_of(4) {
            return Err(GpuError::InvalidArgument(
                "command signature stride must be four-byte aligned",
            ));
        }
        if self.stride.saturating_mul(self.arguments) > MAX_COMMAND_BYTES {
            return Err(GpuError::OutOfMemory);
        }
        Ok(())
    }

    pub fn record_len(&self) -> Result<usize> {
        self.validate()?;
        self.stride
            .checked_mul(self.arguments)
            .ok_or(GpuError::OutOfBounds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_keep_recording_order_and_reset_invalidates_them() {
        let mut memory = CommandMemory::new(9);
        let first = memory.append(RecordedCommand::Draw, &[1, 2, 3, 4]).unwrap();
        let second = memory.append(RecordedCommand::Dispatch, &[5, 6]).unwrap();
        assert_eq!(memory.payload(first).unwrap(), &[1, 2, 3, 4]);
        assert_eq!(second.offset, 4);
        assert_eq!(memory.records()[1].command, RecordedCommand::Dispatch);
        memory.reset();
        assert!(memory.payload(first).is_err());
        assert!(memory.is_empty());
        let third = memory.append(RecordedCommand::Barrier, &[7]).unwrap();
        assert_eq!(third.generation, first.generation + 1);
        assert_eq!(third.offset, 0);
    }

    #[test]
    fn forged_and_wrapping_handles_are_rejected() {
        let mut memory = CommandMemory::new(1);
        let valid = memory.append(RecordedCommand::Draw, &[1, 2, 3, 4]).unwrap();
        let forged = CommandHandle {
            memory: 2,
            generation: 1,
            offset: 0,
            len: 0,
        };
        assert!(memory.payload(forged).is_err());
        assert!(
            memory
                .payload(CommandHandle { offset: 1, ..valid })
                .is_err()
        );
        assert!(memory.payload(CommandHandle { len: 3, ..valid }).is_err());
        let wrapping = CommandHandle {
            memory: 1,
            generation: 1,
            offset: usize::MAX,
            len: 1,
        };
        assert!(memory.payload(wrapping).is_err());
    }

    #[test]
    fn signature_size_and_bounds_are_checked() {
        assert!(
            CommandSignature {
                stride: 16,
                arguments: 3,
                node_mask: 1
            }
            .validate()
            .is_ok()
        );
        assert_eq!(
            CommandSignature {
                stride: 16,
                arguments: 3,
                node_mask: 1
            }
            .record_len()
            .unwrap(),
            48
        );
        assert!(
            CommandSignature {
                stride: 15,
                arguments: 1,
                node_mask: 0
            }
            .validate()
            .is_err()
        );
        assert!(
            CommandSignature {
                stride: usize::MAX,
                arguments: 2,
                node_mask: 0
            }
            .validate()
            .is_err()
        );
    }
}
