//! Media Foundation is host pass-through except for the source resolver.
//!
//! The host resolver would fetch network URLs past `modules::net`. Titles get
//! a COM proxy that accepts local files only, rewrites virtual-drive paths,
//! and forwards caller-provided byte streams unchanged. This is a
//! GPL-3.0-or-later port of VIctory-7900XTX's `victory-hle/src/modules/media.rs`.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use super::files;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const UNSUPPORTED_SCHEME: HRESULT = 0xC00D_36C3_u32 as i32;

const IID_IUNKNOWN: [u8; 16] = guid(0x0000_0000, 0x0000, 0x0000, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
const IID_RESOLVER: [u8; 16] = guid(
    0xFBE5_A32D,
    0xA497,
    0x4B61,
    [0xBB, 0x85, 0x97, 0xB1, 0xA8, 0x48, 0xA6, 0xE3],
);

const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> [u8; 16] {
    let (a, b, c) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes());
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6],
        d[7],
    ]
}

/// Returns the local URL to hand to the host, or `(scheme, host)` for a URL
/// that could make the host leave this machine.
fn local(url: &[u16]) -> Result<Vec<u16>, (String, String)> {
    let text = String::from_utf16_lossy(url);
    let drive = |s: &str| {
        let b = s.as_bytes();
        b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
    };
    let host_of = |rest: &str| rest.split(['/', '\\']).next().unwrap_or("").to_string();
    let share = |s: &str| {
        let b = s.as_bytes();
        b.len() >= 2 && b[..2].iter().all(|c| b"/\\".contains(c))
    };
    let path = if let Some(rest) = text.strip_prefix(r"\\?\") {
        if !drive(rest) {
            return Err(("unc".into(), host_of(rest.trim_start_matches("UNC\\"))));
        }
        text.clone()
    } else if let Some(rest) = text.strip_prefix(r"\??\") {
        if !drive(rest) {
            return Err(("unc".into(), host_of(rest.trim_start_matches("UNC\\"))));
        }
        return Ok(with_nul(url));
    } else if share(&text) {
        return Err(("unc".into(), host_of(&text[2..])));
    } else if drive(&text) {
        text.clone()
    } else if let Some((scheme, rest)) = text.split_once(':').filter(|(s, _)| {
        s.len() > 1
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"+-.".contains(&c))
    }) {
        let scheme = scheme.to_ascii_lowercase();
        let authority = rest.strip_prefix("//");
        if scheme != "file" {
            return Err((scheme, authority.map(host_of).unwrap_or_default()));
        }
        let path = match authority {
            Some(rest) => {
                let host = host_of(rest);
                if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                    return Err((scheme, host));
                }
                &rest[host.len()..]
            }
            None => rest,
        };
        let whole = percent_decode(path);
        let path = percent_decode(path.trim_start_matches(['/', '\\'])).replace('/', "\\");
        if !drive(&path) {
            // `file:////server/share` is `\\server\share` to the host;
            // a localhost authority must not disguise the same form.
            if share(&whole) {
                return Err((scheme, host_of(whole.trim_start_matches(['/', '\\']))));
            }
            return Ok(with_nul(url));
        }
        path
    } else {
        return Ok(with_nul(url));
    };
    let wide: Vec<u16> = path.encode_utf16().collect();
    Ok(files::translate(&wide).unwrap_or_else(|| with_nul(&wide)))
}

fn with_nul(s: &[u16]) -> Vec<u16> {
    s.iter().copied().chain([0]).collect()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = b
            .get(i + 1..i + 3)
            .filter(|h| h.iter().all(|c| c.is_ascii_hexdigit()))
            .and_then(|h| std::str::from_utf8(h).ok());
        match (b[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(v)) => {
                out.push(v);
                i += 3;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Checks the URL and logs each refused scheme/host pair once.
fn checked(url: *const u16) -> Result<Vec<u16>, HRESULT> {
    if url.is_null() {
        return Err(E_POINTER);
    }
    // SAFETY: the title supplies a NUL-terminated wide string.
    let len = (0..)
        .take_while(|&i| unsafe { url.add(i).read() } != 0)
        .count();
    // SAFETY: `len` initialized characters precede the NUL found above.
    let wide = unsafe { std::slice::from_raw_parts(url, len) };
    local(wide).map_err(|(scheme, host)| {
        static REFUSED: Mutex<Option<HashSet<(String, String)>>> = Mutex::new(None);
        let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
        if refused
            .get_or_insert_with(HashSet::new)
            .insert((scheme.clone(), host.clone()))
        {
            crate::tracing::warn!(
                scheme,
                host,
                "media: refused a URL that is not a local file"
            );
        }
        UNSUPPORTED_SCHEME
    })
}

#[repr(C)]
struct Host {
    vtable: *const *const (),
}

impl Host {
    unsafe fn method<F: Copy>(this: *mut Host, n: usize) -> F {
        // SAFETY: the caller names the real slot signature on a live host resolver.
        unsafe { std::mem::transmute_copy(&*(*this).vtable.add(n)) }
    }
}

#[repr(C)]
pub struct Resolver {
    vtable: &'static Methods,
    host: *mut Host,
    refs: AtomicU32,
}

type Unknown = *mut c_void;

#[repr(C)]
struct Methods {
    query_interface:
        extern "system" fn(*mut Resolver, *const [u8; 16], *mut *mut c_void) -> HRESULT,
    add_ref: extern "system" fn(*mut Resolver) -> u32,
    release: extern "system" fn(*mut Resolver) -> u32,
    create_from_url: extern "system" fn(
        *mut Resolver,
        *const u16,
        u32,
        Unknown,
        *mut u32,
        *mut Unknown,
    ) -> HRESULT,
    create_from_stream: extern "system" fn(
        *mut Resolver,
        Unknown,
        *const u16,
        u32,
        Unknown,
        *mut u32,
        *mut Unknown,
    ) -> HRESULT,
    begin_from_url: extern "system" fn(
        *mut Resolver,
        *const u16,
        u32,
        Unknown,
        *mut Unknown,
        Unknown,
        Unknown,
    ) -> HRESULT,
    end_from_url: extern "system" fn(*mut Resolver, Unknown, *mut u32, *mut Unknown) -> HRESULT,
    begin_from_stream: extern "system" fn(
        *mut Resolver,
        Unknown,
        *const u16,
        u32,
        Unknown,
        *mut Unknown,
        Unknown,
        Unknown,
    ) -> HRESULT,
    end_from_stream: extern "system" fn(*mut Resolver, Unknown, *mut u32, *mut Unknown) -> HRESULT,
    cancel: extern "system" fn(*mut Resolver, Unknown) -> HRESULT,
}

static METHODS: Methods = Methods {
    query_interface,
    add_ref,
    release,
    create_from_url,
    create_from_stream,
    begin_from_url,
    end_from_url,
    begin_from_stream,
    end_from_stream,
    cancel,
};

fn host(this: *mut Resolver) -> *mut Host {
    // SAFETY: proxy methods run while a reference keeps the object alive.
    unsafe { (*this).host }
}

/// Only IUnknown and IMFSourceResolver escape. Returning the host resolver
/// directly would bypass the offline URL checks.
extern "system" fn query_interface(
    this: *mut Resolver,
    iid: *const [u8; 16],
    out: *mut *mut c_void,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    // SAFETY: checked non-null IID and output.
    unsafe {
        let iid = *iid;
        let found = iid == IID_IUNKNOWN || iid == IID_RESOLVER;
        out.write(if found {
            this.cast()
        } else {
            std::ptr::null_mut()
        });
        if found {
            add_ref(this);
            S_OK
        } else {
            E_NOINTERFACE
        }
    }
}

fn refs<'a>(this: *mut Resolver) -> &'a AtomicU32 {
    // SAFETY: as in `host`.
    unsafe { &(*this).refs }
}

extern "system" fn add_ref(this: *mut Resolver) -> u32 {
    let refs = refs(this);
    let mut current = refs.load(Ordering::Relaxed);
    loop {
        if current == u32::MAX {
            return u32::MAX;
        }
        match refs.compare_exchange_weak(current, current + 1, Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) => return current + 1,
            Err(seen) => current = seen,
        }
    }
}

extern "system" fn release(this: *mut Resolver) -> u32 {
    let left = refs(this).fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: made by `MFCreateSourceResolver`; the last reference is gone.
        let proxy = unsafe { Box::from_raw(this) };
        // SAFETY: slot 2 of the host resolver is Release.
        let release: extern "system" fn(*mut Host) -> u32 = unsafe { Host::method(proxy.host, 2) };
        release(proxy.host);
    }
    left
}

fn clear_object(object: *mut Unknown, error: HRESULT) -> HRESULT {
    if !object.is_null() {
        // SAFETY: the caller supplied an output pointer.
        unsafe { object.write(std::ptr::null_mut()) };
    }
    error
}

extern "system" fn create_from_url(
    this: *mut Resolver,
    url: *const u16,
    flags: u32,
    props: Unknown,
    kind: *mut u32,
    object: *mut Unknown,
) -> HRESULT {
    let url = match checked(url) {
        Ok(url) => url,
        Err(error) => return clear_object(object, error),
    };
    let host = host(this);
    // SAFETY: slot 3 is CreateObjectFromURL and `url` is local and NUL-ended.
    let f: extern "system" fn(
        *mut Host,
        *const u16,
        u32,
        Unknown,
        *mut u32,
        *mut Unknown,
    ) -> HRESULT = unsafe { Host::method(host, 3) };
    f(host, url.as_ptr(), flags, props, kind, object)
}

extern "system" fn begin_from_url(
    this: *mut Resolver,
    url: *const u16,
    flags: u32,
    props: Unknown,
    cookie: *mut Unknown,
    callback: Unknown,
    state: Unknown,
) -> HRESULT {
    let url = match checked(url) {
        Ok(url) => url,
        Err(error) => return error,
    };
    let host = host(this);
    // SAFETY: slot 5 is BeginCreateObjectFromURL.
    let f: extern "system" fn(
        *mut Host,
        *const u16,
        u32,
        Unknown,
        *mut Unknown,
        Unknown,
        Unknown,
    ) -> HRESULT = unsafe { Host::method(host, 5) };
    f(host, url.as_ptr(), flags, props, cookie, callback, state)
}

extern "system" fn create_from_stream(
    this: *mut Resolver,
    stream: Unknown,
    url: *const u16,
    flags: u32,
    props: Unknown,
    kind: *mut u32,
    object: *mut Unknown,
) -> HRESULT {
    let host = host(this);
    // SAFETY: slot 4 receives only the caller's stream; the URL is a handler hint.
    let f: extern "system" fn(
        *mut Host,
        Unknown,
        *const u16,
        u32,
        Unknown,
        *mut u32,
        *mut Unknown,
    ) -> HRESULT = unsafe { Host::method(host, 4) };
    f(host, stream, url, flags, props, kind, object)
}

extern "system" fn end_from_url(
    this: *mut Resolver,
    result: Unknown,
    kind: *mut u32,
    object: *mut Unknown,
) -> HRESULT {
    let host = host(this);
    // SAFETY: slot 6 is EndCreateObjectFromURL.
    let f: extern "system" fn(*mut Host, Unknown, *mut u32, *mut Unknown) -> HRESULT =
        unsafe { Host::method(host, 6) };
    f(host, result, kind, object)
}

#[allow(clippy::too_many_arguments)]
extern "system" fn begin_from_stream(
    this: *mut Resolver,
    stream: Unknown,
    url: *const u16,
    flags: u32,
    props: Unknown,
    cookie: *mut Unknown,
    callback: Unknown,
    state: Unknown,
) -> HRESULT {
    let host = host(this);
    // SAFETY: slot 7 is BeginCreateObjectFromByteStream.
    let f: extern "system" fn(
        *mut Host,
        Unknown,
        *const u16,
        u32,
        Unknown,
        *mut Unknown,
        Unknown,
        Unknown,
    ) -> HRESULT = unsafe { Host::method(host, 7) };
    f(host, stream, url, flags, props, cookie, callback, state)
}

extern "system" fn end_from_stream(
    this: *mut Resolver,
    result: Unknown,
    kind: *mut u32,
    object: *mut Unknown,
) -> HRESULT {
    let host = host(this);
    // SAFETY: slot 8 is EndCreateObjectFromByteStream.
    let f: extern "system" fn(*mut Host, Unknown, *mut u32, *mut Unknown) -> HRESULT =
        unsafe { Host::method(host, 8) };
    f(host, result, kind, object)
}

extern "system" fn cancel(this: *mut Resolver, cookie: Unknown) -> HRESULT {
    let host = host(this);
    // SAFETY: slot 9 is CancelObjectCreation.
    let f: extern "system" fn(*mut Host, Unknown) -> HRESULT = unsafe { Host::method(host, 9) };
    f(host, cookie)
}

/// Creates the guarded proxy around the host resolver.
pub extern "system" fn MFCreateSourceResolver(out: *mut *mut Resolver) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    static CREATE: OnceLock<Option<usize>> = OnceLock::new();
    let Some(create) =
        *CREATE.get_or_init(|| crate::host::function("mfplat.dll", "MFCreateSourceResolver"))
    else {
        return UNSUPPORTED_SCHEME;
    };
    // SAFETY: the resolved host function has this exact signature.
    let create: extern "system" fn(*mut *mut Host) -> HRESULT =
        unsafe { std::mem::transmute(create) };
    let mut host = std::ptr::null_mut();
    let hr = create(&mut host);
    if hr < 0 {
        if !host.is_null() {
            // SAFETY: the host may return an object alongside a failure; slot 2 releases it.
            let release: extern "system" fn(*mut Host) -> u32 = unsafe { Host::method(host, 2) };
            release(host);
        }
        return hr;
    }
    if host.is_null() {
        return E_POINTER;
    }
    let proxy = Box::new(Resolver {
        vtable: &METHODS,
        host,
        refs: AtomicU32::new(1),
    });
    // SAFETY: checked output and exclusive allocation ownership.
    unsafe { out.write(Box::into_raw(proxy)) };
    S_OK
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "media",
        dlls: &["mfplat.dll"],
        exports: vec![hle_export!(MFCreateSourceResolver)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn text(v: &[u16]) -> String {
        String::from_utf16_lossy(v.strip_suffix(&[0]).unwrap_or(v))
    }

    #[test]
    fn percent_decode_requires_two_hex_digits() {
        assert_eq!(percent_decode("%20"), " ");
        assert_eq!(percent_decode("%+1"), "%+1");
        assert_eq!(percent_decode("%2"), "%2");
        assert_eq!(percent_decode("%%20"), "% ");
        assert_eq!(percent_decode("a%2Gb"), "a%2Gb");
    }

    #[test]
    fn only_local_files_reach_the_host() {
        let refused = |url: &str| local(&wide(url)).unwrap_err();
        assert_eq!(
            refused("https://cdn.example.com/a.mp4"),
            ("https".into(), "cdn.example.com".into())
        );
        assert_eq!(refused("RTSP://10.0.0.1:554/x").0, "rtsp");
        assert_eq!(refused("mms://h/x").0, "mms");
        assert_eq!(
            refused(r"\\server\share\a.mp4"),
            ("unc".into(), "server".into())
        );
        assert_eq!(
            refused("file://server/share/a.mp4"),
            ("file".into(), "server".into())
        );

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("movies")).unwrap();
        std::fs::write(dir.path().join("movies").join("intro.mp4"), b"1").unwrap();
        std::fs::write(dir.path().join("movies").join("intro a.mp4"), b"2").unwrap();
        let letter = files::mount(dir.path()).expect("a free drive letter");
        let host = text(&local(&wide(&format!(r"{letter}:\movies\intro.mp4"))).unwrap());
        assert_eq!(
            std::fs::read(&host).ok().as_deref(),
            Some(&b"1"[..]),
            "{host}"
        );
        let from_url =
            text(&local(&wide(&format!("file:///{letter}:/movies/intro%20a.mp4"))).unwrap());
        assert_eq!(
            std::fs::read(&from_url).ok().as_deref(),
            Some(&b"2"[..]),
            "{from_url}"
        );
        assert_eq!(
            text(&local(&wide("file:///C:/Windows/a.wav")).unwrap()),
            r"C:\Windows\a.wav"
        );
        assert_eq!(text(&local(&wide("clip.mp4")).unwrap()), "clip.mp4");
    }

    const SHARE_PATHS: [&str; 3] = [
        r"/\server\share\a.mp4",
        r"\/server/share/a.mp4",
        r"\??\UNC\server\share\a.mp4",
    ];
    const SHARE_URLS: [&str; 6] = [
        "file:////server/share/a.mp4",
        "file://///server/share/a.mp4",
        "file://localhost//server/share/a.mp4",
        r"file:\\server\share\a.mp4",
        "file:/%5Cserver/share/a.mp4",
        "file:///%5C%5Cserver/share/a.mp4",
    ];

    #[test]
    fn shares_are_refused_however_they_are_spelled() {
        let asked = |url: &str| local(&wide(url)).map(|v| text(&v));
        for path in SHARE_PATHS {
            assert_eq!(asked(path), Err(("unc".into(), "server".into())), "{path}");
        }
        for url in SHARE_URLS {
            assert_eq!(asked(url), Err(("file".into(), "server".into())), "{url}");
        }
        for local_file in [
            r"\movies\a.mp4",
            "file:///movies/a.mp4",
            r"\??\C:\Windows\a.wav",
            "file://localhost/movies/a.mp4",
        ] {
            assert_eq!(asked(local_file), Ok(local_file.into()), "{local_file}");
        }
        assert_eq!(
            asked("file:////C:/Windows/a.wav"),
            Ok(r"C:\Windows\a.wav".into())
        );
    }

    static FAKE_RELEASES: AtomicU32 = AtomicU32::new(0);
    extern "system" fn fake_release(_: *mut Host) -> u32 {
        FAKE_RELEASES.fetch_add(1, Ordering::Relaxed) + 1
    }
    extern "system" fn fake_unused(_: *mut Host) -> u32 {
        1
    }
    struct FakeVtable([*const (); 10]);
    // SAFETY: function addresses only, and the table is never mutated.
    unsafe impl Sync for FakeVtable {}
    static FAKE_VTABLE: FakeVtable = FakeVtable([
        fake_unused as *const (),
        fake_unused as *const (),
        fake_release as *const (),
        fake_unused as *const (),
        fake_unused as *const (),
        fake_unused as *const (),
        fake_unused as *const (),
        fake_unused as *const (),
        fake_unused as *const (),
        fake_unused as *const (),
    ]);

    #[test]
    fn query_interface_and_release_are_lifetime_safe() {
        FAKE_RELEASES.store(0, Ordering::Relaxed);
        let host = Host {
            vtable: FAKE_VTABLE.0.as_ptr(),
        };
        let proxy = Box::new(Resolver {
            vtable: &METHODS,
            host: std::ptr::from_ref(&host).cast_mut(),
            refs: AtomicU32::new(1),
        });
        let this = Box::into_raw(proxy);
        let mut object = std::ptr::null_mut();
        assert_eq!(query_interface(this, &IID_RESOLVER, &mut object), S_OK);
        assert_eq!(object, this.cast());
        assert_eq!(release(this), 1);
        assert_eq!(
            query_interface(this, &[0xAA; 16], &mut object),
            E_NOINTERFACE
        );
        assert!(object.is_null());
        assert_eq!(release(this), 0);
        assert_eq!(FAKE_RELEASES.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn refused_url_clears_the_object_output() {
        let host = Host {
            vtable: FAKE_VTABLE.0.as_ptr(),
        };
        let proxy = Resolver {
            vtable: &METHODS,
            host: std::ptr::from_ref(&host).cast_mut(),
            refs: AtomicU32::new(1),
        };
        let url: Vec<u16> = wide("https://example.invalid/a.mp4")
            .into_iter()
            .chain([0])
            .collect();
        let mut object = std::ptr::dangling_mut::<c_void>();
        assert_eq!(
            create_from_url(
                std::ptr::from_ref(&proxy).cast_mut(),
                url.as_ptr(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut object,
            ),
            UNSUPPORTED_SCHEME
        );
        assert!(object.is_null());
        assert_eq!(MFCreateSourceResolver(std::ptr::null_mut()), E_POINTER);
    }

    #[test]
    fn interface_ids_are_the_resolvers() {
        assert_eq!(&IID_IUNKNOWN[8..], &[0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
        assert_eq!(&IID_RESOLVER[..4], &[0x2D, 0xA3, 0xE5, 0xFB]);
    }
}
