//! Console DirectStorage request and status ABI, from the VIctory-7900XTX
//! baseline (Marvisak and contributors, GPL-3.0-or-later).

use std::ffi::{c_char, c_void};
use std::fs::File;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread::{self, JoinHandle};

use x2x_formats::bcpack::{self, Tables};

use super::{
    E_NOINTERFACE, E_NOTIMPL, E_POINTER, Guid, HRESULT, IUNKNOWN, Methods, Object, Out, S_OK,
    StorageFile, This, file, put,
};
use crate::modules::xasync::{E_INVALIDARG, E_PENDING};

const E_ABORT: HRESULT = 0x8000_4004_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const EOF: HRESULT = 0x8007_0026_u32 as i32;
const INVALID_DATA: HRESULT = 0x8007_000D_u32 as i32;
const ZLIB: u64 = 1;
const BCPACK: u64 = 0xf << 1;
const MEMORY_SOURCE: u64 = 1 << 22;

#[repr(C)]
struct Instance<T> {
    base: Object,
    state: T,
}

fn make<T>(base: Object, state: T) -> *mut c_void {
    Arc::into_raw(Arc::new(Instance { base, state }))
        .cast_mut()
        .cast()
}

extern "system" fn query<T>(this: *const Instance<T>, iid: *const Guid, out: Out) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the title passes a GUID or null.
    if unsafe { iid.as_ref() } == Some(&IUNKNOWN) {
        add_ref(this);
        put(out, this.cast_mut().cast())
    } else {
        put(out, std::ptr::null_mut());
        E_NOINTERFACE
    }
}

extern "system" fn add_ref<T>(this: *const Instance<T>) -> u32 {
    // SAFETY: the caller holds a reference from make.
    unsafe { Arc::increment_strong_count(this) };
    // SAFETY: the cloned reference is returned to the caller via the raw pointer.
    let owner = std::mem::ManuallyDrop::new(unsafe { Arc::from_raw(this) });
    Arc::strong_count(&owner) as u32
}

extern "system" fn release<T>(this: *const Instance<T>) -> u32 {
    // SAFETY: the caller gives up one reference, which is dropped on return.
    let owner = unsafe { Arc::from_raw(this) };
    (Arc::strong_count(&owner) - 1) as u32
}

type Status = Arc<[AtomicI32]>;

pub(super) extern "system" fn create_status(
    _: This,
    capacity: u32,
    _: *const c_char,
    _: *const Guid,
    out: Out,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    put(out, std::ptr::null_mut());
    if capacity == 0 {
        return E_INVALIDARG;
    }
    let mut entries = Vec::new();
    if entries.try_reserve_exact(capacity as usize).is_err() {
        return E_OUTOFMEMORY;
    }
    entries.resize_with(capacity as usize, || AtomicI32::new(S_OK));
    let entries: Status = entries.into();
    put(
        out,
        make(Object::new("dstorage status array", &STATUS), entries),
    )
}

extern "system" fn status_result(this: *const Instance<Status>, index: u32) -> HRESULT {
    // SAFETY: the caller holds this status array.
    unsafe { &*this }
        .state
        .get(index as usize)
        .map_or(E_INVALIDARG, |entry| entry.load(Ordering::Acquire))
}

extern "system" fn is_complete(this: *const Instance<Status>, index: u32) -> bool {
    status_result(this, index) != E_PENDING
}

static STATUS: Methods<5> = Methods([
    query::<Status> as *const (),
    add_ref::<Status> as *const (),
    release::<Status> as *const (),
    is_complete as *const (),
    status_result as *const (),
]);

#[repr(C)]
pub(super) struct QueueDesc {
    source_type: u64,
    capacity: u16,
    priority: i8,
    name: *const c_char,
    flags: u64,
}

#[repr(C)]
struct Request {
    options: u64,
    destination: *mut u8,
    page_offset: u64,
    destination_size: u32,
    source: *const c_void,
    offset: u64,
    source_size: u32,
    intermediate_size: u32,
    tag: u64,
    name: *const c_char,
}

const _: () = assert!(size_of::<Request>() == 0x48 && size_of::<QueueDesc>() == 0x20);

enum Source {
    File(Arc<File>, u64),
    Memory(*const u8),
}

struct Read {
    source: Source,
    source_size: usize,
    destination: *mut u8,
    destination_size: usize,
    zlib: bool,
    bcpack: u8,
    intermediate_size: usize,
}

// SAFETY: DirectStorage callers keep the source and destination ranges valid
// and coordinate access until their status completes or the queue closes.
unsafe impl Send for Read {}

impl Read {
    fn new(request: &Request) -> Result<Self, HRESULT> {
        if request.options & !(ZLIB | BCPACK | MEMORY_SOURCE) != 0 {
            return Err(E_NOTIMPL);
        }
        let zlib = request.options & ZLIB != 0;
        let bcpack = ((request.options & BCPACK) >> 1) as u8;
        if request.source.is_null()
            || request.destination.is_null()
            || (!zlib && bcpack == 0 && request.source_size > request.destination_size)
        {
            return Err(E_INVALIDARG);
        }
        let source = if request.options & MEMORY_SOURCE != 0 {
            Source::Memory(request.source.cast())
        } else {
            // SAFETY: file requests refer to a live object returned by OpenFile.
            Source::File(
                unsafe { &*request.source.cast::<StorageFile>() }.source(),
                request.offset,
            )
        };
        Ok(Self {
            source,
            source_size: request.source_size as usize,
            destination: request.destination,
            destination_size: request.destination_size as usize,
            zlib,
            bcpack,
            intermediate_size: request.intermediate_size as usize,
        })
    }

    fn execute(self) -> Result<(), HRESULT> {
        let mut bytes = buffer(self.source_size)?;
        match self.source {
            Source::File(file, offset) => {
                file::read_exact_at(&file, offset, &mut bytes).map_err(|error| {
                    match error.kind() {
                        ErrorKind::UnexpectedEof => EOF,
                        ErrorKind::InvalidInput => E_INVALIDARG,
                        _ => error.raw_os_error().map_or(INVALID_DATA, |code| {
                            (0x8007_0000 | (code as u32 & 0xFFFF)) as HRESULT
                        }),
                    }
                })?
            }
            Source::Memory(pointer) => {
                // SAFETY: the title keeps the memory source alive through completion.
                bytes.copy_from_slice(unsafe {
                    std::slice::from_raw_parts(pointer, self.source_size)
                });
            }
        }
        if self.zlib {
            let limit = if self.bcpack == 0 {
                self.destination_size
            } else {
                self.intermediate_size
            };
            bytes = x2x_formats::zlib::decompress_zlib(&bytes, limit).map_err(|_| INVALID_DATA)?;
        }
        if self.bcpack != 0 {
            static TABLES: OnceLock<Result<Tables, bcpack::Error>> = OnceLock::new();
            let tables = TABLES
                .get_or_init(Tables::builtin)
                .as_ref()
                .map_err(|_| INVALID_DATA)?;
            let mut decoded = buffer(self.destination_size)?;
            bcpack::decode(self.bcpack, &bytes, &mut decoded, tables).map_err(|_| INVALID_DATA)?;
            bytes = decoded;
        }
        // SAFETY: the title guarantees the destination remains writable, and
        // request validation or decompression bounded this copy to its size.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.destination, bytes.len()) };
        Ok(())
    }
}

fn buffer(len: usize) -> Result<Vec<u8>, HRESULT> {
    let mut result = Vec::new();
    result.try_reserve_exact(len).map_err(|_| E_OUTOFMEMORY)?;
    result.resize(len, 0);
    Ok(result)
}

enum Command {
    Read(Result<Read, HRESULT>),
    Status(Status, usize),
}

struct Submissions {
    pending: Vec<Command>,
    sender: mpsc::SyncSender<Vec<Command>>,
    worker: JoinHandle<()>,
}

struct Queue {
    capacity: usize,
    stopping: Arc<AtomicBool>,
    submissions: Mutex<Option<Submissions>>,
}

impl Queue {
    fn new(capacity: usize) -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel::<Vec<Command>>(1);
        let stopping = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stopping);
        let worker = thread::Builder::new()
            .name("x2x-dstorage".into())
            .spawn(move || {
                let mut first_error = S_OK;
                for batch in receiver {
                    for command in batch {
                        match command {
                            Command::Read(read) if !stopped.load(Ordering::Acquire) => {
                                if let Err(hr) = read.and_then(Read::execute)
                                    && first_error == S_OK
                                {
                                    first_error = hr;
                                }
                            }
                            Command::Read(_) => {
                                if first_error == S_OK {
                                    first_error = E_ABORT;
                                }
                            }
                            Command::Status(entries, index) => {
                                entries[index].store(first_error, Ordering::Release);
                                first_error = S_OK;
                            }
                        }
                    }
                }
            })?;
        Ok(Self {
            capacity,
            stopping,
            submissions: Mutex::new(Some(Submissions {
                pending: Vec::new(),
                sender,
                worker,
            })),
        })
    }

    fn enqueue(&self, command: Command) {
        let mut submissions = self
            .submissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(submissions) = submissions.as_mut() else {
            abort(command);
            return;
        };
        if submissions.pending.len() == self.capacity {
            Self::send(submissions);
        }
        submissions.pending.push(command);
    }

    fn send(submissions: &mut Submissions) {
        if !submissions.pending.is_empty()
            && let Err(error) = submissions
                .sender
                .send(std::mem::take(&mut submissions.pending))
        {
            error.0.into_iter().for_each(abort);
        }
    }

    fn close(&self) {
        let mut submissions = self
            .submissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(submissions) = submissions.take() {
            self.stopping.store(true, Ordering::Release);
            drop(submissions.sender);
            let _ = submissions.worker.join();
            // A pending marker can cover an earlier submitted read. Publish
            // cancellation only once no worker can still write its buffer.
            submissions.pending.into_iter().for_each(abort);
        }
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        self.close();
    }
}

fn abort(command: Command) {
    if let Command::Status(entries, index) = command {
        entries[index].store(E_ABORT, Ordering::Release);
    }
}

pub(super) extern "system" fn create_queue(
    _: This,
    desc: *const QueueDesc,
    _: *const Guid,
    out: Out,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    put(out, std::ptr::null_mut());
    // SAFETY: the description is null or points to the console ABI structure.
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    match Queue::new(usize::from(desc.capacity).saturating_sub(1).max(1)) {
        Ok(queue) => put(out, make(Object::new("dstorage queue", &QUEUE), queue)),
        Err(_) => E_OUTOFMEMORY,
    }
}

type QueueRef = *const Instance<Queue>;

extern "system" fn enqueue_request(this: QueueRef, request: *const Request) {
    // SAFETY: the title holds the queue, and passes a request or null.
    if let Some(request) = unsafe { request.as_ref() } {
        // SAFETY: the call holds the queue reference.
        unsafe { &*this }
            .state
            .enqueue(Command::Read(Read::new(request)));
    }
}

extern "system" fn enqueue_status(this: QueueRef, array: *const Instance<Status>, index: u32) {
    // SAFETY: the title passes a live status array or null.
    let Some(array) = (unsafe { array.as_ref() }) else {
        return;
    };
    if let Some(entry) = array.state.get(index as usize)
        && entry.swap(E_PENDING, Ordering::AcqRel) != E_PENDING
    {
        // SAFETY: the call holds the queue reference.
        unsafe { &*this }
            .state
            .enqueue(Command::Status(Arc::clone(&array.state), index as usize));
    }
}

extern "system" fn submit(this: QueueRef) {
    // SAFETY: the call holds the queue reference.
    let queue = &unsafe { &*this }.state;
    let mut submissions = queue
        .submissions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(submissions) = submissions.as_mut() {
        Queue::send(submissions);
    }
}

extern "system" fn close(this: QueueRef) {
    // SAFETY: the call holds the queue reference.
    unsafe { &*this }.state.close();
}

static QUEUE: Methods<12> = Methods([
    query::<Queue> as *const (),
    add_ref::<Queue> as *const (),
    release::<Queue> as *const (),
    enqueue_request as *const (),
    enqueue_status as *const (),
    super::unsupported as *const (),
    submit as *const (),
    super::unsupported as *const (),
    close as *const (),
    super::unsupported as *const (),
    super::unsupported as *const (),
    super::unsupported as *const (),
]);

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::modules::{
        dstorage::{DStorageGetFactory, FACTORY},
        files,
    };

    fn slot<F: Copy>(object: *mut c_void, index: usize) -> F {
        // SAFETY: tests pass our COM objects and name the matching slot ABI.
        unsafe {
            let address = (*object.cast::<*const *const ()>()).add(index).read();
            std::mem::transmute_copy(&address)
        }
    }

    fn queue_and_status(factory: *mut c_void) -> (*mut c_void, *mut c_void) {
        type CreateQueue = extern "system" fn(This, *const QueueDesc, *const Guid, Out) -> HRESULT;
        type CreateStatus =
            extern "system" fn(This, u32, *const c_char, *const Guid, Out) -> HRESULT;
        let desc = QueueDesc {
            source_type: 0,
            capacity: 8,
            priority: 0,
            name: std::ptr::null(),
            flags: 1,
        };
        let mut queue = std::ptr::null_mut();
        let mut status = std::ptr::null_mut();
        assert_eq!(
            slot::<CreateQueue>(factory, 10)(factory.cast(), &desc, &IUNKNOWN, &mut queue),
            S_OK
        );
        assert_eq!(
            slot::<CreateStatus>(factory, 5)(
                factory.cast(),
                3,
                std::ptr::null(),
                &IUNKNOWN,
                &mut status
            ),
            S_OK
        );
        (queue, status)
    }

    #[test]
    fn asynchronous_requests_complete_with_the_requested_bytes() {
        let dir = crate::tempfile::tempdir().unwrap();
        let archive = b"first second third";
        std::fs::write(dir.path().join("archive.bin"), archive).unwrap();
        let drive = files::mount(dir.path()).unwrap();
        let path: Vec<u16> = format!(r"{drive}:\archive.bin")
            .encode_utf16()
            .chain([0])
            .collect();
        let mut factory = std::ptr::null_mut();
        assert_eq!(DStorageGetFactory(&FACTORY, &mut factory), S_OK);
        let (queue, status) = queue_and_status(factory);
        type Open = extern "system" fn(This, *const u16, *const Guid, Out) -> HRESULT;
        let mut source = std::ptr::null_mut();
        assert_eq!(
            slot::<Open>(factory, 4)(factory.cast(), path.as_ptr(), &IUNKNOWN, &mut source),
            S_OK
        );

        type Unary = extern "system" fn(*mut c_void);
        type Release = extern "system" fn(*mut c_void) -> u32;
        let enqueue = slot::<extern "system" fn(*mut c_void, *const Request)>(queue, 3);
        let mark = slot::<extern "system" fn(*mut c_void, *mut c_void, u32)>(queue, 4);
        let result = slot::<extern "system" fn(*mut c_void, u32) -> HRESULT>(status, 4);
        let mut bytes = [0; 6];
        let mut decompressed = [0; 5];
        let mut failed = [0xAA; 3];
        let mut abandoned = [0xBB; 2];
        let packed =
            x2x_formats::zlib::compress(b"third", x2x_formats::zlib::Header::Zlib, 6).unwrap();
        let request = Request {
            options: 0,
            destination: bytes.as_mut_ptr(),
            page_offset: 0,
            destination_size: 6,
            source,
            offset: 6,
            source_size: 6,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        enqueue(queue, &request);
        enqueue(
            queue,
            &Request {
                options: MEMORY_SOURCE | ZLIB,
                source: packed.as_ptr().cast(),
                source_size: packed.len() as u32,
                destination: decompressed.as_mut_ptr(),
                destination_size: 5,
                ..request
            },
        );
        mark(queue, status, 0);
        enqueue(
            queue,
            &Request {
                offset: archive.len() as u64 - 1,
                source_size: 3,
                destination: failed.as_mut_ptr(),
                destination_size: 3,
                ..request
            },
        );
        mark(queue, status, 1);
        assert_eq!(slot::<Release>(source, 2)(source), 0);
        assert_eq!(result(status, 0), E_PENDING);
        assert_eq!(bytes, [0; 6]);
        slot::<Unary>(queue, 6)(queue);
        let deadline = Instant::now() + Duration::from_secs(5);
        while result(status, 1) == E_PENDING && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        let completed = result(status, 1);
        enqueue(
            queue,
            &Request {
                options: MEMORY_SOURCE,
                source: archive.as_ptr().cast(),
                source_size: 2,
                destination: abandoned.as_mut_ptr(),
                destination_size: 2,
                ..request
            },
        );
        mark(queue, status, 2);
        slot::<Unary>(queue, 8)(queue);

        assert_eq!(completed, EOF);
        assert_eq!(result(status, 0), S_OK);
        assert_eq!(result(status, 2), E_ABORT);
        assert_eq!(&bytes, b"second");
        assert_eq!(&decompressed, b"third");
        assert_eq!(failed, [0xAA; 3]);
        assert_eq!(abandoned, [0xBB; 2]);
        assert_eq!(slot::<Release>(queue, 2)(queue), 0);
        assert_eq!(slot::<Release>(status, 2)(status), 0);
    }
}
