//! Changed-dword relay and ordered landing jobs.
//!
//! Contract ported from VIctory-7900XTX's `victory-gpu::{land, relay}` under
//! GPL-3.0-or-later. A page's own copy-back never saves that page into itself.
//! All pieces targeting one 64 KiB destination are one job in source order;
//! landing is complete before a later landing may start.

use std::collections::BTreeMap;

use crate::error::{GpuError, Result};
use crate::title_memory::{ADDRESS_SPACE, PAGE_SIZE};

#[derive(Debug)]
pub struct ShadowCopy {
    pub title_offset: u64,
    /// Host page from which relay reads. It may equal the destination only for
    /// an in-place copy, which is filtered from copy-back.
    pub source_page: u64,
    pub host: Vec<u8>,
    pub dirty: bool,
}

impl ShadowCopy {
    pub fn new(title_offset: u64, source_page: u64, host: Vec<u8>) -> Result<Self> {
        if !host.len().is_multiple_of(PAGE_SIZE)
            || !title_offset.is_multiple_of(PAGE_SIZE as u64)
            || !source_page.is_multiple_of(PAGE_SIZE as u64)
        {
            return Err(GpuError::InvalidArgument(
                "shadow copies cover aligned 64 KiB pages",
            ));
        }
        let end = title_offset
            .checked_add(host.len() as u64)
            .ok_or(GpuError::OutOfBounds)?;
        let source_end = source_page
            .checked_add(host.len() as u64)
            .ok_or(GpuError::OutOfBounds)?;
        if end > ADDRESS_SPACE || source_end > ADDRESS_SPACE {
            return Err(GpuError::OutOfBounds);
        }
        Ok(Self {
            title_offset,
            source_page,
            host,
            dirty: false,
        })
    }

    pub fn mark_dirty(&mut self, page: u64) -> Result<()> {
        if !page.is_multiple_of(PAGE_SIZE as u64) {
            return Err(GpuError::InvalidArgument("dirty page is not aligned"));
        }
        let relative = page
            .checked_sub(self.title_offset)
            .ok_or(GpuError::OutOfBounds)?;
        if relative >= self.host.len() as u64 {
            return Err(GpuError::OutOfBounds);
        }
        self.dirty = true;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LandingWrite {
    pub source_copy: usize,
    pub source_offset: usize,
    pub destination: u64,
}

#[derive(Debug, Clone)]
pub struct LandingJob {
    pub destination_page: u64,
    pub writes: Vec<LandingWrite>,
}

/// Compares only pages marked by shader views. Dwords retain source order;
/// duplicate destinations are resolved by applying that order at landing.
pub fn plan_landing(copies: &mut [ShadowCopy], title: &[u8]) -> Result<Vec<LandingJob>> {
    let mut jobs: BTreeMap<u64, LandingJob> = BTreeMap::new();
    for (copy_index, copy) in copies.iter_mut().enumerate() {
        if !copy.dirty {
            continue;
        }
        for (page_index, chunk) in copy.host.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
            let title_page = copy.title_offset + (page_index * PAGE_SIZE) as u64;
            // A page's own copy-back must not save that page for itself.
            if title_page == copy.source_page + (page_index * PAGE_SIZE) as u64 {
                continue;
            }
            if !title_page.is_multiple_of(PAGE_SIZE as u64) {
                return Err(GpuError::InvalidArgument("unaligned copy destination"));
            }
            let title_at = usize::try_from(title_page).map_err(|_| GpuError::OutOfBounds)?;
            if title_at
                .checked_add(PAGE_SIZE)
                .is_none_or(|end| end > title.len())
            {
                continue;
            }
            let job = jobs.entry(title_page).or_insert_with(|| LandingJob {
                destination_page: title_page,
                writes: Vec::new(),
            });
            for (word, bytes) in chunk.as_chunks::<4>().0.iter().enumerate() {
                let title_word = title_at + word * 4;
                if bytes.as_slice() != &title[title_word..title_word + 4] {
                    job.writes.push(LandingWrite {
                        source_copy: copy_index,
                        source_offset: word * 4,
                        destination: title_page + (word * 4) as u64,
                    });
                }
            }
        }
        copy.dirty = false;
    }
    Ok(jobs.into_values().collect())
}

/// Applies one complete landing. The next call is a separate, later landing;
/// no work from it can overtake this one.
pub fn apply_landing(title: &mut [u8], copies: &[ShadowCopy], job: &LandingJob) -> Result<()> {
    for write in &job.writes {
        let source_copy = copies.get(write.source_copy).ok_or(GpuError::OutOfBounds)?;
        let source_end = write
            .source_offset
            .checked_add(4)
            .ok_or(GpuError::OutOfBounds)?;
        let bytes = source_copy
            .host
            .get(write.source_offset..source_end)
            .ok_or(GpuError::OutOfBounds)?;
        let at = usize::try_from(write.destination).map_err(|_| GpuError::OutOfBounds)?;
        let end = at.checked_add(4).ok_or(GpuError::OutOfBounds)?;
        title
            .get_mut(at..end)
            .ok_or(GpuError::OutOfBounds)?
            .copy_from_slice(bytes);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(page: u64, word: usize, value: u32) -> Vec<u8> {
        let mut bytes = vec![0; PAGE_SIZE];
        bytes[word * 4..word * 4 + 4].copy_from_slice(&value.to_le_bytes());
        let _ = page;
        bytes
    }

    #[test]
    fn changed_dwords_land_and_unchanged_pages_cost_no_host_copy() {
        let mut copies =
            vec![ShadowCopy::new(PAGE_SIZE as u64, 0, host(0, 2, 0x1122_3344)).unwrap()];
        copies[0].mark_dirty(PAGE_SIZE as u64).unwrap();
        let mut title = vec![0; PAGE_SIZE * 2];
        let jobs = plan_landing(&mut copies, &title).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].writes.len(), 1);
        apply_landing(&mut title, &copies, &jobs[0]).unwrap();
        assert_eq!(
            &title[PAGE_SIZE + 8..PAGE_SIZE + 12],
            &0x1122_3344u32.to_le_bytes()
        );
        assert!(plan_landing(&mut copies, &title).unwrap().is_empty());
    }

    #[test]
    fn malformed_landing_ranges_return_errors_instead_of_wrapping() {
        let copies = vec![ShadowCopy::new(0, PAGE_SIZE as u64, vec![0; PAGE_SIZE]).unwrap()];
        let mut title = vec![0; PAGE_SIZE];
        let job = LandingJob {
            destination_page: 0,
            writes: vec![LandingWrite {
                source_copy: 0,
                source_offset: PAGE_SIZE - 2,
                destination: 0,
            }],
        };
        assert!(apply_landing(&mut title, &copies, &job).is_err());
        let job = LandingJob {
            destination_page: 0,
            writes: vec![LandingWrite {
                source_copy: 0,
                source_offset: usize::MAX,
                destination: 0,
            }],
        };
        assert!(apply_landing(&mut title, &copies, &job).is_err());
        let job = LandingJob {
            destination_page: 0,
            writes: vec![LandingWrite {
                source_copy: 0,
                source_offset: 0,
                destination: u64::MAX,
            }],
        };
        assert!(apply_landing(&mut title, &copies, &job).is_err());
        assert!(ShadowCopy::new(0, u64::MAX - (PAGE_SIZE as u64 - 1), vec![0; PAGE_SIZE]).is_err());
    }

    #[test]
    fn pieces_for_one_destination_are_one_ordered_job() {
        let mut copies = vec![
            ShadowCopy::new(PAGE_SIZE as u64, 0, host(0, 0, 1)).unwrap(),
            ShadowCopy::new(PAGE_SIZE as u64, 2 * PAGE_SIZE as u64, host(0, 0, 2)).unwrap(),
            ShadowCopy::new(2 * PAGE_SIZE as u64, 3 * PAGE_SIZE as u64, host(0, 0, 3)).unwrap(),
        ];
        for copy in &mut copies {
            copy.mark_dirty(copy.title_offset).unwrap();
        }
        let mut title = vec![0; PAGE_SIZE * 3];
        let jobs = plan_landing(&mut copies, &title).unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].destination_page, PAGE_SIZE as u64);
        assert_eq!(jobs[0].writes.len(), 2);
        apply_landing(&mut title, &copies, &jobs[0]).unwrap();
        // Later source wins, but only after both pieces have been planned as
        // one destination job rather than two independent landings.
        assert_eq!(&title[PAGE_SIZE..PAGE_SIZE + 4], &2u32.to_le_bytes());
    }

    #[test]
    fn a_page_does_not_recursively_save_its_own_copy_back() {
        let mut copy = ShadowCopy::new(0, 0, host(0, 0, 7)).unwrap();
        copy.mark_dirty(0).unwrap();
        let title = vec![0; PAGE_SIZE];
        let jobs = plan_landing(&mut [copy], &title).unwrap();
        assert!(jobs.is_empty());
    }
}
