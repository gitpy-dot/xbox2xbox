//! Opt-in Windows output smoke test using the SDK's XAudio2.9 ABI.

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use crate::{HleResolver, HostPolicy, ImportResolver, ImportSymbol, Provenance, Resolution};
use x2x_formats::xma;

type Pointer = *mut c_void;

#[repr(C, packed)]
struct WaveFormat {
    tag: u16,
    channels: u16,
    rate: u32,
    average_bytes: u32,
    block_align: u16,
    bits: u16,
    extra: u16,
}

#[repr(C, packed)]
struct Buffer {
    flags: u32,
    size: u32,
    data: *const u8,
    play_begin: u32,
    play_length: u32,
    loop_begin: u32,
    loop_length: u32,
    loop_count: u32,
    context: Pointer,
}

#[repr(C, packed)]
#[derive(Default)]
struct VoiceState {
    buffer: Pointer,
    queued: u32,
    played: u64,
}

fn method<F: Copy>(object: Pointer, index: usize) -> F {
    // SAFETY: this test uses SDK interfaces and supplies each slot's type.
    unsafe {
        let address = (*object.cast::<*const *const ()>()).add(index).read();
        std::mem::transmute_copy(&address)
    }
}

struct Engine(Pointer);

impl Drop for Engine {
    fn drop(&mut self) {
        method::<extern "system" fn(Pointer) -> u32>(self.0, 2)(self.0);
    }
}

struct Voice(Pointer);

impl Drop for Voice {
    fn drop(&mut self) {
        method::<extern "system" fn(Pointer)>(self.0, 18)(self.0);
    }
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: Pointer, flags: u32) -> i32;
    fn CoUninitialize();
}

struct Com;

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: the test initialized COM on this same thread.
        unsafe { CoUninitialize() };
    }
}

fn check(result: i32, action: &str) {
    assert!(result >= 0, "{action} failed with {result:#010x}");
}

#[ignore = "opens the current default Windows audio device"]
#[test]
fn windows_xaudio2_consumes_decoded_pcm() {
    let packets = super::tests::silent_stream();
    let frame = xma::read_frame(&packets, 32).unwrap();
    let mut pcm = Vec::new();
    xma::Decoder::new(1, 48_000)
        .decode(&frame.data, frame.bits, &mut pcm)
        .unwrap();
    assert_eq!(pcm.len(), xma::FRAME_SAMPLES);

    let resolver = HleResolver::new(HostPolicy::default());
    let Resolution::Found {
        address,
        provenance: Provenance::Host,
    } = resolver.resolve("xaudio2_9.dll", &ImportSymbol::Ordinal(1))
    else {
        panic!("host XAudio2 ordinal 1 did not resolve");
    };
    assert_eq!(
        Some(address),
        crate::host::function("xaudio2_9.dll", "XAudio2Create")
    );
    // SAFETY: COM is initialized on the test thread; zero selects the MTA.
    check(unsafe { CoInitializeEx(null_mut(), 0) }, "CoInitializeEx");
    let _com = Com;
    type Create = extern "system" fn(*mut Pointer, u32, u32) -> i32;
    // SAFETY: address was checked against the named System32 export.
    let create: Create = unsafe { std::mem::transmute(address) };
    let mut engine = null_mut();
    check(create(&mut engine, 0, 1), "XAudio2Create");
    let engine = Engine(engine);

    type Master = extern "system" fn(
        Pointer,
        *mut Pointer,
        u32,
        u32,
        u32,
        *const u16,
        *const c_void,
        i32,
    ) -> i32;
    let mut master = null_mut();
    check(
        method::<Master>(engine.0, 7)(engine.0, &mut master, 0, 0, 0, null(), null(), 6),
        "CreateMasteringVoice",
    );
    let _master = Voice(master);

    let format = WaveFormat {
        tag: 1,
        channels: 1,
        rate: 48_000,
        average_bytes: 96_000,
        block_align: 2,
        bits: 16,
        extra: 0,
    };
    type Source = extern "system" fn(
        Pointer,
        *mut Pointer,
        *const WaveFormat,
        u32,
        f32,
        Pointer,
        *const c_void,
        *const c_void,
    ) -> i32;
    let mut source = null_mut();
    check(
        method::<Source>(engine.0, 5)(
            engine.0,
            &mut source,
            &format,
            0,
            2.0,
            null_mut(),
            null(),
            null(),
        ),
        "CreateSourceVoice",
    );
    let voice = Voice(source);
    let buffer = Buffer {
        flags: 0,
        size: size_of_val(pcm.as_slice()) as u32,
        data: pcm.as_ptr().cast(),
        play_begin: 0,
        play_length: 0,
        loop_begin: 0,
        loop_length: 0,
        loop_count: 0,
        context: null_mut(),
    };
    type Submit = extern "system" fn(Pointer, *const Buffer, *const c_void) -> i32;
    check(
        method::<Submit>(voice.0, 21)(voice.0, &buffer, null()),
        "SubmitSourceBuffer",
    );
    check(
        method::<extern "system" fn(Pointer) -> i32>(engine.0, 8)(engine.0),
        "StartEngine",
    );
    check(
        method::<extern "system" fn(Pointer, u32, u32) -> i32>(voice.0, 19)(voice.0, 0, 0),
        "Start",
    );

    let state = method::<extern "system" fn(Pointer, *mut VoiceState, u32)>(voice.0, 25);
    let mut playback = VoiceState::default();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        state(voice.0, &mut playback, 0);
        if playback.queued == 0 || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let (queued, played) = (playback.queued, playback.played);
    assert_eq!(queued, 0);
    assert_eq!(played, pcm.len() as u64);
}
