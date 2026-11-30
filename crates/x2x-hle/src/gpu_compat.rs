//! Phase-two compatibility surface for GPU notifications.
//!
//! GPU memory replication is phase 4/5. These hooks are intentionally no-ops
//! except for the read/remap coordination needed by XMem's synthetic tests.

use std::ffi::c_void;
use std::sync::{LazyLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

static REMAP_LOCK: LazyLock<RwLock<()>> = LazyLock::new(|| RwLock::new(()));

pub fn title_memory_remapping() -> RwLockWriteGuard<'static, ()> {
    REMAP_LOCK
        .write()
        .unwrap_or_else(|error| error.into_inner())
}

pub fn title_memory_reading() -> RwLockReadGuard<'static, ()> {
    REMAP_LOCK.read().unwrap_or_else(|error| error.into_inner())
}

pub fn title_memory_allocated(_at: usize, _size: usize) {}
pub fn title_memory_freed(_at: usize, _size: usize) {}
pub fn title_memory_section(_handle: usize, _size: u64, _committed: bool) {}
pub fn title_memory_section_gone(_handle: usize) {}
pub fn title_memory_written(_at: usize, _size: usize, _whole: bool) {}
pub fn kernel_will_write(_at: usize, _size: usize) {}
pub fn title_memory_unmapping(_at: usize, _size: usize) {}
pub fn title_memory_remapped(_at: usize, _size: usize) {}
pub fn title_memory_view(_at: usize, _size: usize, _section: usize, _offset: u64) {}
pub fn title_memory_splitting(_at: usize, _size: usize) {}
pub fn kernel_writing(_at: usize, _size: usize) -> bool {
    false
}

/// Read an explicit diagnostic boolean switch; numeric and automatic values
/// remain for their normal parsers.
#[cfg(all(windows, feature = "diagnostics"))]
pub fn switched(name: &str) -> Option<bool> {
    std::env::var(name)
        .ok()
        .and_then(|value| match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "on" => Some(true),
            "0" | "false" | "off" => Some(false),
            _ => None,
        })
}

pub mod titlewrite {
    pub fn import(_name: &str, address: usize) -> usize {
        address
    }
}

pub mod port_descriptors {
    pub fn import(_name: &str, address: usize) -> usize {
        address
    }
}

pub mod timeline {
    pub fn import(_name: &str, address: usize) -> usize {
        address
    }
    pub fn span(_name: &str) -> Span {
        Span
    }
    pub struct Span;
}

pub mod pipeline {
    pub fn save_pipeline_cache() {}
}

pub mod console {
    use std::sync::atomic::{AtomicU8, Ordering};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u8)]
    pub enum Console {
        SeriesX,
        SeriesS,
    }

    static CURRENT: AtomicU8 = AtomicU8::new(0);

    pub fn set(value: Console) {
        CURRENT.store(value as u8, Ordering::Release);
    }

    pub fn current() -> Console {
        match CURRENT.load(Ordering::Acquire) {
            1 => Console::SeriesS,
            _ => Console::SeriesX,
        }
    }

    impl Console {
        pub const fn name(self) -> &'static str {
            match self {
                Self::SeriesX => "Xbox Series X",
                Self::SeriesS => "Xbox Series S",
            }
        }

        pub const fn title_memory(self) -> (usize, usize) {
            match self {
                Self::SeriesX => (10 << 30, 7 << 29),
                Self::SeriesS => (0, 7776 << 20),
            }
        }
    }
}

/// A title may safely cast this only as an opaque display-deferral handle.
pub type PowerHandle = *mut c_void;
