//! File-opening ABI and positional reads, adapted from VIctory-7900XTX
//! (Marvisak and contributors, GPL-3.0-or-later).

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::windows::{
    ffi::OsStringExt,
    fs::{FileExt, OpenOptionsExt},
};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use super::{E_NOINTERFACE, E_POINTER, Guid, HRESULT, IUNKNOWN, Methods, Object, Out, S_OK, This};
use crate::modules::{files, xasync::E_INVALIDARG};

/// A DirectStorage file object. Its last COM reference owns the host handle.
#[repr(C)]
pub struct StorageFile {
    base: Object,
    refs: AtomicU32,
    file: Arc<File>,
}

impl StorageFile {
    /// Reads the entire requested byte range at an explicit 64-bit offset.
    pub fn read_exact_at(&self, offset: u64, dest: &mut [u8]) -> io::Result<()> {
        read_exact_at(&self.file, offset, dest)
    }

    pub(super) fn source(&self) -> Arc<File> {
        self.file.clone()
    }
}

pub(super) fn read_exact_at(file: &File, mut offset: u64, mut dest: &mut [u8]) -> io::Result<()> {
    offset
        .checked_add(dest.len() as u64)
        .ok_or(ErrorKind::InvalidInput)?;
    while !dest.is_empty() {
        match file.seek_read(dest, offset) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(bytes) => {
                offset += bytes as u64;
                dest = &mut dest[bytes..];
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) extern "system" fn open(
    _: This,
    path: *const u16,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the title supplies space for one COM pointer.
    unsafe { out.write(std::ptr::null_mut()) };
    if path.is_null() || iid.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes a NUL-terminated UTF-16 path.
    let path = unsafe {
        let len = (0..).take_while(|&index| *path.add(index) != 0).count();
        std::slice::from_raw_parts(path, len)
    };
    // Resolve only the mounted title namespace. The reference leaves the
    // file IID opaque at this slot, so we retain that behavior.
    let Some(host_path) = files::translate(path) else {
        return E_INVALIDARG;
    };
    const FILE_SHARE_READ: u32 = 1;
    let path = OsString::from_wide(&host_path[..host_path.len() - 1]);
    let file = match OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
    {
        Ok(file) => file,
        Err(error) => {
            return error.raw_os_error().map_or(E_INVALIDARG, |code| {
                (0x8007_0000 | (code as u32 & 0xFFFF)) as HRESULT
            });
        }
    };
    let object = Box::new(StorageFile {
        base: Object::new("dstorage file", &VTABLE),
        refs: AtomicU32::new(1),
        file: Arc::new(file),
    });
    // SAFETY: the checked output holds one pointer, with initial ownership.
    unsafe { out.write(Box::into_raw(object).cast()) };
    S_OK
}

extern "system" fn query(this: *mut StorageFile, iid: *const Guid, out: Out) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the IID is null or points to a GUID and out holds one pointer.
    unsafe {
        if iid.as_ref() == Some(&IUNKNOWN) {
            add_ref(this);
            out.write(this.cast());
            S_OK
        } else {
            out.write(std::ptr::null_mut());
            E_NOINTERFACE
        }
    }
}

extern "system" fn add_ref(this: *const StorageFile) -> u32 {
    // SAFETY: the caller holds a reference to this file.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn release(this: *mut StorageFile) -> u32 {
    // SAFETY: the caller transfers a reference to this file.
    let left = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference owns the allocation from open.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

static VTABLE: Methods<8> = Methods([
    query as *const (),
    add_ref as *const (),
    release as *const (),
    super::unsupported as *const (),
    super::unsupported as *const (),
    super::unsupported as *const (),
    super::unsupported as *const (),
    super::unsupported as *const (),
]);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::dstorage::{DStorageGetFactory, FACTORY};

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn reads_requested_ranges_from_a_mounted_archive() {
        let dir = crate::tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..4096).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.path().join("archive.bin"), &data).unwrap();
        let drive = files::mount(dir.path()).unwrap();
        let mut factory = std::ptr::null_mut();
        assert_eq!(DStorageGetFactory(&FACTORY, &mut factory), S_OK);
        type Open = extern "system" fn(This, *const u16, *const Guid, Out) -> HRESULT;
        // SAFETY: the factory has a vtable first, with OpenFile at slot four.
        let open: Open =
            unsafe { std::mem::transmute((*factory.cast::<*const *const ()>()).add(4).read()) };
        let mut out = factory;
        let missing = wide(&format!(r"{drive}:\missing.bin"));
        assert_eq!(
            open(factory.cast(), missing.as_ptr(), &IUNKNOWN, &mut out),
            0x8007_0002_u32 as i32
        );
        assert!(out.is_null());

        let archive = wide(&format!(r"{drive}:\archive.bin"));
        assert_eq!(
            open(factory.cast(), archive.as_ptr(), &IUNKNOWN, &mut out),
            S_OK
        );
        let object = out.cast::<StorageFile>();
        let mut identity = std::ptr::null_mut();
        assert_eq!(query(object, &IUNKNOWN, &mut identity), S_OK);
        assert_eq!(identity, out);
        // SAFETY: the test holds both returned references during the reads.
        let file = unsafe { &*object };
        let mut bytes = [0; 31];
        for offset in [1021, 0, data.len() - bytes.len()] {
            file.read_exact_at(offset as u64, &mut bytes).unwrap();
            assert_eq!(bytes, data[offset..offset + bytes.len()]);
        }
        assert_eq!(
            file.read_exact_at(data.len() as u64, &mut bytes)
                .unwrap_err()
                .kind(),
            ErrorKind::UnexpectedEof
        );
        assert_eq!(
            file.read_exact_at(u64::MAX, &mut bytes).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(release(object), 1);
        assert_eq!(release(object), 0);
    }
}
