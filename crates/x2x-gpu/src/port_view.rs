//! A private second view of a title memory section for renderer port #1.
//!
//! Mapping a section through another view gives the CPU and a host heap the
//! same bytes. This module owns only the view and validates its range; opening
//! that address as a D3D12 heap belongs to the host-resource layer.

use std::io;

/// Ported graphics memory is below 4 GiB and is mapped in 64 KiB units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortRange {
    offset: u64,
    len: usize,
}

impl PortRange {
    pub fn new(offset: u64, len: usize) -> io::Result<Self> {
        const GRANULARITY: u64 = 64 << 10;
        const BELOW_4_GIB: u64 = 1 << 32;
        if len == 0
            || !len.is_multiple_of(GRANULARITY as usize)
            || !offset.is_multiple_of(GRANULARITY)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "renderer port ranges must be nonempty 64 KiB multiples",
            ));
        }
        let end = offset.checked_add(len as u64).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "renderer port range overflow")
        })?;
        if end > BELOW_4_GIB {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "renderer port range crosses 4 GiB",
            ));
        }
        Ok(Self { offset, len })
    }

    pub const fn offset(self) -> u64 {
        self.offset
    }

    pub const fn len(self) -> usize {
        self.len
    }

    pub const fn is_empty(self) -> bool {
        false
    }
}

#[cfg(windows)]
pub use windows::MappedSectionView;

#[cfg(windows)]
mod windows {
    use std::io;
    use std::ptr;

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Memory as mem;

    use super::PortRange;

    /// A writable private view of an existing section. The section handle must
    /// stay open and grant `FILE_MAP_WRITE` for at least the view's lifetime.
    pub struct MappedSectionView {
        address: mem::MEMORY_MAPPED_VIEW_ADDRESS,
        len: usize,
    }

    impl std::fmt::Debug for MappedSectionView {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter
                .debug_struct("MappedSectionView")
                .field("address", &(self.address.Value as usize))
                .field("len", &self.len)
                .finish()
        }
    }

    impl MappedSectionView {
        /// Maps `range` through a second view of `section`.
        ///
        /// # Safety
        ///
        /// `section` must name a live writable file-mapping object, and the
        /// caller must keep it open until this view is dropped. No other
        /// requirement is placed on the title's existing views.
        pub unsafe fn map(section: HANDLE, range: PortRange) -> io::Result<Self> {
            // SAFETY: the caller guarantees a live writable section for at
            // least this view's lifetime.
            let address = unsafe {
                mem::MapViewOfFile(
                    section,
                    mem::FILE_MAP_WRITE,
                    (range.offset() >> 32) as u32,
                    range.offset() as u32,
                    range.len(),
                )
            };
            if address.Value.is_null() {
                return Err(io::Error::last_os_error());
            }
            let view = Self {
                address,
                len: range.len(),
            };
            if !view.committed() {
                drop(view);
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "renderer port section contains uncommitted pages",
                ));
            }
            Ok(view)
        }

        fn committed(&self) -> bool {
            let mut here = self.address.Value as usize;
            let end = here
                .checked_add(self.len)
                .expect("a valid mapped view cannot wrap its address space");
            while here < end {
                // SAFETY: MEMORY_BASIC_INFORMATION is plain data and zero is
                // a valid initial value for VirtualQuery.
                let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
                // SAFETY: `here` is inside our mapped view and `info` has the
                // exact size required by VirtualQuery.
                if unsafe {
                    mem::VirtualQuery(Some(here as *const _), &mut info, size_of_val(&info))
                } == 0
                    || info.State != mem::MEM_COMMIT
                {
                    return false;
                }
                let Some(next) = (info.BaseAddress as usize).checked_add(info.RegionSize) else {
                    return false;
                };
                if next <= here || next > end {
                    return false;
                }
                here = next;
            }
            true
        }

        pub const fn address(&self) -> *mut u8 {
            self.address.Value.cast()
        }

        pub const fn len(&self) -> usize {
            self.len
        }

        pub const fn is_empty(&self) -> bool {
            self.len == 0
        }

        /// Writes bytes through this view.
        ///
        /// # Safety
        ///
        /// The range must be in bounds and must not be accessed concurrently
        /// through another Rust reference. The title may access its own views
        /// only under its normal synchronization guarantees.
        pub unsafe fn write(&mut self, offset: usize, bytes: &[u8]) -> io::Result<()> {
            let end = offset.checked_add(bytes.len()).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "write range overflow")
            })?;
            if end > self.len {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "write is outside the renderer port view",
                ));
            }
            // SAFETY: the caller guarantees bounds and exclusive access; the
            // destination is our writable mapped view.
            unsafe {
                ptr::copy_nonoverlapping(bytes.as_ptr(), self.address().add(offset), bytes.len())
            };
            Ok(())
        }
    }

    impl Drop for MappedSectionView {
        fn drop(&mut self) {
            // SAFETY: this view was returned by MapViewOfFile and is dropped
            // once. No host heap may outlive it by contract.
            let _ = unsafe { mem::UnmapViewOfFile(self.address) };
        }
    }

    #[cfg(test)]
    mod tests {
        use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_READ, PAGE_READWRITE, SEC_RESERVE,
        };

        use super::*;

        struct Section(windows::Win32::Foundation::HANDLE);

        impl Drop for Section {
            fn drop(&mut self) {
                // SAFETY: all views have been dropped before the section.
                unsafe { CloseHandle(self.0) }.expect("close synthetic section");
            }
        }

        fn section(size: usize, reserve: bool) -> Section {
            let protection = if reserve {
                PAGE_READWRITE | SEC_RESERVE
            } else {
                PAGE_READWRITE
            };
            // SAFETY: this creates a synthetic pagefile-backed section with
            // no relationship to any title or device.
            let handle = unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    None,
                    protection,
                    (size as u64 >> 32) as u32,
                    size as u32,
                    None,
                )
            }
            .expect("create synthetic section");
            Section(handle)
        }

        fn view(section: &Section, len: usize) -> MappedSectionView {
            // SAFETY: the synthetic section is live and readable for the
            // returned view's lifetime.
            let address = unsafe { mem::MapViewOfFile(section.0, FILE_MAP_READ, 0, 0, len) };
            assert!(!address.Value.is_null(), "{}", io::Error::last_os_error());
            MappedSectionView { address, len }
        }

        #[test]
        fn a_second_view_aliases_the_same_section_bytes() {
            const SIZE: usize = 128 << 10;
            let section = section(SIZE, false);
            let title = view(&section, SIZE);
            let range = PortRange::new(0, SIZE).unwrap();
            // SAFETY: the section outlives both views and was opened writable.
            let mut host = unsafe { MappedSectionView::map(section.0, range) }.unwrap();
            let bytes = (0..SIZE)
                .map(|i| (i.wrapping_mul(37) & 0xff) as u8)
                .collect::<Vec<_>>();
            // SAFETY: the title view is not accessed while host writes.
            unsafe { host.write(64 << 10, &bytes[64 << 10..]) }.unwrap();
            // SAFETY: the title view remains live and no other thread accesses
            // it while this immutable slice is used.
            let observed = unsafe {
                std::slice::from_raw_parts(
                    title.address().add(64 << 10).cast::<u8>(),
                    SIZE - (64 << 10),
                )
            };
            assert_eq!(observed, &bytes[64 << 10..]);
            assert_ne!(
                title.address() as usize,
                host.address() as usize,
                "distinct virtual-address aliases"
            );
        }

        #[test]
        fn uncommitted_pages_are_rejected_without_retaining_a_view() {
            let section = section(128 << 10, true);
            // SAFETY: the section is writable and outlives the attempted view.
            // Its pages are all reserved, so the private view must be dropped.
            let error =
                unsafe { MappedSectionView::map(section.0, PortRange::new(0, 128 << 10).unwrap()) }
                    .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_ranges_are_aligned_nonempty_and_below_four_gib() {
        assert_eq!(PortRange::new(0, 64 << 10).unwrap().offset(), 0);
        assert!(PortRange::new(1, 64 << 10).is_err());
        assert!(PortRange::new(0, 1).is_err());
        assert!(PortRange::new(0, 0).is_err());
        assert!(PortRange::new((1 << 32) - (64 << 10), 64 << 10).is_ok());
        assert!(PortRange::new((1 << 32) - (64 << 10), 128 << 10).is_err());
        assert!(PortRange::new(u64::MAX - 1, 64 << 10).is_err());
    }
}
