# Porting notes

Platform ports are tracked below. Only the implementations explicitly listed
as current are claimed working in xbox2xbox. Reference projects are read-only
study; GPL code may be ported with provenance, but no game or proprietary asset
is copied. Baseline parity is VIctory-7900XTX 2026-11-26 per AGENTS.md;
VIctory-NVIDIA is additional orientation, not parity baseline. NVIDIA-specific
DLSS/FSR/frame generation is not mandatory.

## Reference reading order (from AGENTS.md)

`C:\Users\seant\Desktop\VIctory-7900XTX`: README; docs/findings.md;
docs/replay.md; docs/fork-ray-tracing.md; docs/README-fxceless.md;
docs/architecture.md; docs/asset-policy.md; Cargo.toml; CI/hooks/xtask;
scripts/play.ps1; then subsystem code/tests. Do not write there.

## Feature tracing required before platform code

For each feature: find entry (title import, CLI, D3D12.X); trace module HLE ->
GPU object -> command list -> host D3D12, or container -> decode -> IR -> emit
-> DXIL; read neighboring tests; write contract (inputs, outputs, invariants,
edge cases); then implement. No invented API; check Microsoft/GDK docs.

## Name mapping

`victory-core->x2x-core`, `victory-pe->x2x-pe`, `victory-loader->x2x-loader`,
`victory-hle->x2x-hle`, `victory-gpu->x2x-gpu`, `victory-shader->x2x-shader`,
`victory-formats->x2x-formats`, `victory-pipeline->x2x-pipeline`,
`victory-game->x2x-title`, `apps/victory->apps/x2x`, `victory.exe->x2x.exe`,
`VICTORY_*->X2X_*`, `.victory-root->.x2x-root`, `victory.toml->x2x.toml`,
`%LOCALAPPDATA%\victory->%LOCALAPPDATA%\xbox2xbox`, `SOURCE_HASH->TRANSLATOR_VERSION`.

## Current status

Phase 1 has begun: `x2x-pe` performs read-only AMD64 PE32+ inspection, including
import symbols and IAT slots, delay imports, exports (also forwarded), TLS
callbacks, the CodeView build record and COFF import libraries, and
`x2x-loader::prepare` makes an inert copy without mapping or executing code.
`x2x inspect` reports image facts and `x2x census` lists imported DLLs without
starting the image. `x2x-shader` reads DXBC containers and the DXIL program
(including the Xbox `XDAT`/`xbop` wrapper); the GFX10 translator is phase 4.
Import binding, Windows mapping, TLS redirection, crash reporting, and the
probe integration tests remain unfinished.
No game files, generated shader dumps, title-derived snippets, screenshots,
caches or logs are included. Known shortcuts are in [shortcuts.md](shortcuts.md).

## GameInput

Adapted `crates/victory-hle/src/modules/gameinput.rs` and its synthetic tests
from VIctory-7900XTX at `014d52dedf837d1ac660a0bd256c4704be9eeb40`
(Marvisak and contributors, GPL-3.0-or-later). The port uses the existing HLE
registry and Windows SDK imports without adding a Cargo dependency. It
registers both ordinal 1 from the baseline and the named `GameInputCreate`
import found in the repository's console import dataset. The baseline's
default persistent virtual pad and separate-slot mode are both available.
Device callback tokens are published before the polling thread can deliver
events.

## DirectStorage file reads and asynchronous queues

The factory's OpenFile slot and the file object's eight-slot layout follow
`crates/victory-hle/src/modules/dstorage.rs` in VIctory-7900XTX at
`014d52dedf837d1ac660a0bd256c4704be9eeb40` (Marvisak and contributors,
GPL-3.0-or-later). This increment opens read-only files in the mounted title
namespace and reads byte ranges at explicit offsets. The queue and status
array vtables follow the same source. A worker per queue runs submitted file
and memory requests in FIFO order. Each status reports the first error in
its group. Requests can copy bytes, inflate zlib, decode BCPack, or run the
two decoders in that order. The synthetic queue test covers a mounted file,
a compressed memory request, short reads and closing before submission.

The reference additionally falls back to host paths and uses a shared,
priority-weighted worker pool with a staging budget, parallel I/O modes and
physical-page destinations. Those paths remain open. Copy-fence visibility
has a CPU contract in `x2x-gpu::budget_gate`. The console command lists
still need host submission and streamed texture uploads before that rule
can be verified on the title path.

## XMA contexts and Windows audio output

The XMA context fields, ACP commands and PCM ring behavior come from
`crates/victory-hle/src/modules/audio.rs` in VIctory-7900XTX at
`014d52dedf837d1ac660a0bd256c4704be9eeb40` (Marvisak and contributors,
GPL-3.0-or-later). The decoder uses the existing `x2x-formats` XMA codec.
The synthetic ACP test checks 26 PCM blocks, ring wrap, input exhaustion
and disable. A separate opt-in smoke sends a decoded synthetic silent
frame through the host XAudio2.9 export resolved by the title import path.
Windows consumed all 512 samples on the default output device. The title
mixer and intro synchronization still require a title run.

## D3D12.X root signature exports

The three root-signature exports follow VIctory-7900XTX's
`crates/victory-gpu/src/root.rs` at `014d52dedf837d1ac660a0bd256c4704be9eeb40`
(Marvisak and contributors, GPL-3.0-or-later). They call System32 D3D12
with the console-only high flag bits removed from a copy of the input.
Windows tests cover serialization, deserialization, and descriptor flags
without creating a D3D12 device.

## Host D3D12 smoke — 2026-11-30

The opt-in host D3D12 smoke tests passed on Microsoft Basic Render Driver (WARP)
and an AMD Radeon RX 7600. The resource smoke verifies host device creation,
one explicit heap, committed and placed buffers, shader-visible CBV/SRV/UAV
descriptors, and null RTV/DSV descriptors. The queue smoke creates a graphics
queue, fence and command list, submits an empty list, signals and waits for the
fence, then resets the list. Neither test renders a frame, loads a title or
exercises the world path.

A separate WARP-only smoke creates a 256-byte `R32_UINT` UAV buffer and a
readback buffer, records `ClearUnorderedAccessViewUint`, transitions the source
to `COPY_SOURCE`, copies it into the readback heap, waits for a fence, maps the
readback resource and compares all 256 bytes. It pins the observed 1D-buffer
clear rule: the first clear component repeats while the y/z components remain
zero. `HostDevice::create` receives explicit `warp: true` options and the test
asserts that the selected adapter is software, so environment variables cannot
silently select hardware. It issues no draw, dispatch or present operation.

A separate real-GPU smoke compiled two synthetic HLSL programs at runtime
(`vs_5_0` and `ps_5_0`), created an empty root signature and graphics pipeline,
and drew a three-vertex fullscreen triangle into a 64x64 offscreen
`R8G8B8A8_UNORM` render target. It recorded an RTV clear, the draw, a
render-target-to-copy-source barrier and a texture-to-buffer copy, submitted the
list, waited for a fence, mapped the readback buffer and verified all 4096
pixels as `[255, 128, 64, 255]`. The test ran on an AMD Radeon RX 7600 and
explicitly rejects a software adapter.

The same test now exercises actual vertex fetching. It creates a 60-byte upload
buffer and a 60-byte default-heap buffer, writes three synthetic vertices with a
20-byte stride (`float2 POSITION` plus `float3 COLOR`), records
`CopyBufferRegion`, transitions the destination to
`VERTEX_AND_CONSTANT_BUFFER`, binds it through `IASetVertexBuffers`, and draws
through a matching input layout and root signature. The second readback again
verified all 4096 pixels on the RX 7600. The wrapper checks the 32-slot input
range, buffer device and dimension, four-byte offset alignment, nonzero size and
stride, checked bounds and GPU-address overflow; CPU tests cover those rejects.
The first vertex run caught an incorrect test-only color offset of 12 bytes;
`float2 POSITION` places `COLOR` at byte 8. No large staging buffer, title file,
game asset or world resource is involved.

The initial pass uses no vertex buffer, swap chain or present operation.
`X2X_GPU_DRAW_VISIBLE=1` additionally creates a 512x512 Win32 window and
flip-model swap chain. That branch compiles a second vertex shader, creates a
separate pipeline and draws a smaller orange triangle centered on a black
background. It presents once and waits in the window message loop until the
user closes the window; both offscreen readback checks remain unchanged.

The synthetic input-layout and vertex-binding scenario is informed by
VIctory-7900XTX's `crates/victory-gpu/tests/replay.rs` `PLAIN` test and the
offscreen helper in `crates/victory-shader/src/emit/host.rs`. xbox2xbox uses its
own checked wrapper and upload-copy-default-buffer path rather than copying the
reference renderer or its direct upload-heap binding shortcut.

The first hardware run also exposed an incorrect CPU check that required every
placed buffer footprint to have height and depth one. A placed footprint for a
texture-to-buffer copy must retain the source texture dimensions, while its row
pitch times height times depth must fit inside the destination buffer. The check
now validates nonzero dimensions, checked footprint arithmetic and buffer bounds;
a CPU regression covers a 256x128 texture footprint and an out-of-bounds variant.

The first hardware run exposed `DXGI_ERROR_DEVICE_REMOVED` at null DSV
creation. The D3D12 contract requires at least one of resource or description;
a null resource needs an explicit typed description. Null RTV and DSV creation
now supplies a 2D description instead of passing null for both arguments. A
CPU regression test pins those descriptions, and the hardware smoke verifies
the corrected calls.

## Host GPU memory target

Discrete GPUs with 6–8 GB of VRAM are the primary target. The host now logs
the initial DXGI process budget and usage for local and non-local memory.
Resource and streaming code can query fresh values through
`HostDevice::video_memory_budget` because Windows changes the budget at
runtime. This follows the budget queries in VIctory-7900XTX's
`victory-gpu/src/host.rs`. Budget enforcement and title memory measurements
remain pending. Acceptance should measure both segments during steady
rendering and streaming peaks on 6 GB and 8 GB cards.

VIctory-xmem adds candidate designs for budget-aware upload deferral,
packing small buffers into placed-resource heaps, and reclaiming texture
blocks. The [roadmap](roadmap.md#как-использовать-victory-xmem) records the
reviewed revision, source files and Windows acceptance criteria.

## Memory telemetry — 2026-12-02

`x2x-gpu/src/memory_telemetry.rs` implements roadmap §Память и стриминг
item 1. Each host device owns an `Arc<MemoryTelemetry>` ledger. Allocation
sites charge and release bytes in `Drop`: explicit heaps as `heaps`, placed
resources as `placed_in_heaps`, committed resources as `committed`, and
upload/readback/GPU-upload commits as `staging`. `shadow` and
`pending_release` are reserved for the shadow-copy and deferred-release
paths and stay at zero until those producers land. A probe line (`target:
x2x::memory`) prints per-category `bytes/peak`, per-queue retained bytes,
the live DXGI budget (`local=usage/budget non_local=…`) and the process
commit (`PagefileUsage` against the system commit ceiling), so a peak can
be attributed to the category that grew and the queue that held memory.
One probe logs at device creation; `X2X_MEMORY_TELEMETRY=<seconds>` adds
probes at command-list submissions no more often than the cadence. The
per-queue retention counters are wired into submission but have no
producers yet — upload and shadow paths will fill them as they land.

## Small-resource pool — 2026-12-02

`x2x-gpu/src/small_pool.rs` implements roadmap §Память и стриминг item 3.
Default-heap buffers of 256 KiB or less are placed at 64 KiB multiples (the
host's placement alignment) in 4 MiB heaps reserved for buffers; larger
buffers keep the committed path. Behavior is modeled on VIctory-xmem's
`victory-gpu/src/card_pool.rs` (commit `4e6fdc0`, author Bushyon; reviewed
revision `d04424865976b18bc0eab85f376e8fef1fe71218` — behavioral reference,
the code here is our own). The pool keeps its own COM reference to every
placed buffer and frees a slot only when no other holder remains, so work
recorded against a buffer still keeps its slot alive; an emptied heap is
released at the same reclaim, and a heap that moves into its index keeps its
buffers' records consistent. `X2X_SMALL_POOL=0` restores the committed path.
Explicit heaps and placed resources report through the memory telemetry
categories added earlier. Tests cover the slot arithmetic, heap removal and a
5 000-buffer fill; a WARP smoke (opt-in, `X2X_GPU_SMOKE=1`) places buffers,
checks distinct aligned addresses, heap release and slot reuse at the same
offset. No producer creates buffers through the pool yet — the upload and
bookkeeping paths that will (roadmap items 3–5 wiring) are still committed
ones; read-back equivalence against the committed path is therefore tested
only for the existing committed smoke, and remains to be pinned when the
first producer lands.

## Background-work throttle — 2026-12-02

`x2x-gpu/src/budget_gate.rs` implements roadmap §Память и стриминг item 2
as CPU-only state, modeled on VIctory-xmem's `victory-gpu/src/residency.rs`
(reviewed revision `d04424865976b18bc0eab85f376e8fef1fe71218`, author
lobomfz — read as a behavioral reference; the code here is our own):
`Throttle` reserves bytes for mandatory work, pauses background work below
a threshold, resumes only above a hysteresis margin, and after an
allocation refusal holds retries for a 500 ms window with the request back
at the queue front. Uploads are never dropped; speculative prefetches are
rejected once the queue cap is reached, bounding the bytes several senders
can accumulate. `CopyTracker` carries the slot rule from the reference
(`VICTORY_SHOW_AFTER`): a slot shows a texture only after the copy fence
completes, and a re-upload hides it again. The synthetic tests vary the
budget mid-run and check resume, refusal retry, FIFO drain without lost
uploads, and the cap. Callers supply headroom (from the telemetry
budgets) and a millisecond clock; wiring into the upload and prefetch
paths happens when those paths land (roadmap tasks 3–5).

## Imported implementation provenance

The PE32+ image, layout and COFF import-library readers in `x2x-pe`
(`src/image.rs`, `src/layout.rs`, `src/implib.rs`) are ports of the
corresponding files from
`C:\Users\seant\Desktop\VIctory-7900XTX\crates\victory-pe`, read on
2026-11-29. They are GPL-3.0-or-later code from the VIctory project and
retain that licence through this GPL-3.0-or-later repository. The port
contains no title bytes; its tests use the test binary and synthetic images
only.

The DXBC container parser and DXIL/Xbox-wrapper parser in `x2x-shader`
(`src/dxbc.rs`, `src/dxil.rs`) are ports of the corresponding files from
`C:\Users\seant\Desktop\VIctory-7900XTX\crates\victory-shader`, read on
2026-11-29. They are GPL-3.0-or-later code from the VIctory project and retain
that licence through this GPL-3.0-or-later repository. The port contains no
title bytes or derived data; its tests construct synthetic containers only.

The full SM 6.6 DXIL emitter in `x2x-shader` (`src/io.rs`, `src/spill.rs`,
`src/bvh.rs`, all of `src/emit/` including `bitcode/census.rs` and
`bitcode/opt.rs`, and the emitter test suites) is a port of the same tree's
`crates/victory-shader`, at revision
`014d52dedf837d1ac660a0bd256c4704be9eeb40`, read on 2026-12-02. It covers
vertex, pixel, compute and mesh programs, user data, samplers, root and heap
descriptor bindings, wave64-on-wave32 handling, the BVH ray test and the
`dxil.dll` validator bridge. It is GPL-3.0-or-later code from the VIctory
project and retains that licence through this GPL-3.0-or-later repository.
Adaptations: `VICTORY_*` environment names became `X2X_*`, the translator
fingerprint/switch list moved into a ported `build.rs`, `windows-sys` was
added for `dxil.dll` loading, the DXBC part-offset alignment check was
relaxed to accept the reference's own unpadded containers, and clippy fixes
changed no behaviour. `TRANSLATOR_VERSION` is 5. The port contains no title
bytes or derived data; its tests are synthetic or skip without GPU/validator.

## Legacy geometry shader front end and mesh reader

The ES+GS handover, triangle-strip stage metadata, and mesh record ABI in
`x2x-shader` follow XCL `amd-dev` at
`41aa60ce842060a597b7e8724896f7bf6a031af5` (GPL-3.0). The sources were
`crates/xcl/src/gpu/dxil/cfg.rs`, `gpu/recomp/mod.rs` (`geometry_program`,
`GsInterface`, `MsInterface`) and `gpu/recomp/emit.rs` (`mesh_passthrough`).
See ivall's `74cd9db58ede1a3a4858f0042e6945539803ad5d` for the geometry
pipeline and bmjask's `b07fbab305851670339b15993a1fb97891941d28` for the
direct DXIL geometry mode.

The implementation reuses the xbox2xbox decoder, SSA builder, signature
writer and DXIL bitcode writer. A pair has one explicit ES-to-GS control-flow
edge, with independently decoded ES and GS ranges. The mesh reader uses a
raw SRV in the existing root view space. It uses the same four-dword header,
float4 slots and packed primitive words as the XCL record. Record capacity
comes from the full 21-invocation bound up to the 9-bit vertex index limit,
so batches above 256 vertices can be split at the mesh read without dropping
geometry at record creation. Only triangles to stream-0 triangle strip and
32-bit vertex outputs are covered by this increment. The compute producer
and D3D12 dispatch and PSO wiring are pending. All fixtures are synthetic.

## Shader range pass

The current VIctory-7900XTX pipeline widens M0-relative VGPR ranges in its IR
and lowers them later; it has no standalone `range::build` module. xbox2xbox's
blueprint requires a separate range pass, so x2x will add it as an explicit
extension: begin with a safe over-approximation and narrow `v_movrel*` ranges
only when per-lane structure proves the bound. Unproven ranges stay wide.

## Progress map widget states — 2026-12-02

The three-state treemap colouring (implemented / stub / not implemented), the
per-section colour key and the `parity items` and `titles running` badges in
`tools/progress.py` are adapted from `omonkeyz/xbox-emulator`
(https://github.com/omonkeyz/xbox-emulator, commit
a618736df799d21d9a565d08893355fc3c96fdf5, GPL-3.0), section colouring and
legend in its `tools/progress/gen.py`. Only the presentation idea is taken; the
measurement rules, data model and rendering are xbox2xbox's own. No game or
proprietary data is copied.

## Xbox console libraries dataset — 2026-12-02

The console-libraries section of the progress map counts exports from
`tools/progress/data/console_exports.json` and shades cells for imports from
`tools/progress/data/title_imports.json`. Both files come from
`omonkeyz/xbox-emulator` (https://github.com/omonkeyz/xbox-emulator, commit
a618736df799d21d9a565d08893355fc3c96fdf5, GPL-3.0), `tools/progress/data/`,
and are committed as the same git blobs (lines LF-normalized by
`.gitattributes`).
They contain DLL, export and import names only — no code or assets — and the
asset-policy checker accepts exactly these blobs (size and git hash), with the
owner decision of 2026-12-02 recorded in `xtask/src/policy.rs` and AGENTS §2.2.
The measurement (which export our HLE implements) and all rendering are
xbox2xbox's own.

## XG layout exports — 2026-12-02

The standalone `xg_xs.dll` exports in `crates/x2x-hle/src/modules/xg.rs` —
`XGInitializeLibrary`, `XGTerminateLibrary`, `XGSetHardwareVersion`,
`XGEnableExclusiveLocking`, `XGEnterExclusiveLock`, `XGLeaveExclusiveLock`,
`XGComputeTexture1DLayout`, `XGComputeTexture2DLayout`,
`XGComputeTexture3DLayout`, `XGCreateTexture1DComputer`,
`XGCreateTexture2DComputer`, `XGCreateTexture3DComputer` and
`XGComputeBufferLayout` — follow the contract of `xg_xs` in
`omonkeyz/xbox-emulator` (https://github.com/omonkeyz/xbox-emulator, commit
a618736df799d21d9a565d08893355fc3c96fdf5, GPL-3.0):
`crates/compat/xg_xs/src/lib.rs`, `layout.rs` and `layout3d.rs`. The ported
part is the ABI: the legacy 32-bit `Tex1DDesc`/`Tex2DDesc`/`Tex3DDesc` field
offsets, the bare swizzle-mode convention (0 linear), the full-mip-chain rule,
the buffer bind/misc masks and 64 KiB tile-pool alignment rule, the library
lifetime answers and the buffer-layout output shape. Tiling and placement math
stay in `x2x-formats`; the reference's CMASK/main-blank planes, DCC codecs and
V4 address equations are not reproduced (recorded in `docs/shortcuts.md`).
`XGCreateTextureComputerFromDescriptor` (descriptor words) remains pending.
The tests are synthetic and the port contains no title bytes.

## Single-plane WARP output — 2026-12-04

The two-buffer flip chain, format families, current-buffer selection,
copy transitions and restoration follow Marvisak and contributors,
VIctory-7900XTX, commit `014d52dedf837d1ac660a0bd256c4704be9eeb40`,
`crates/victory-gpu/src/{host,descriptor,queue}.rs` (GPL-3.0-or-later).
The resource serial, copy-on-write command generations and software-only
clear diagnostic are local. No title payloads are retained in the repository.
A bounded WARP run reached 512 successful DXGI calls for matching clears.
At that checkpoint the queue had accepted 1024 submissions and 4679 direct
draw calls. Those draws still need translation and execution.

## Console device hardware configuration, placement and driver level — 2026-12-04

Device slots 68 (`HardwareConfiguration` reply), 72 (driver level, accepted
range 5..=10), 77 (`CreateComponentPlacedResourceX`) and 44
(`CreatePlacedResourceX`, placement at a GPU address) in
`crates/x2x-gpu/src/{device,console_resource}.rs` follow the slot numbering
and contract of `omonkeyz/xbox-emulator`
(https://github.com/omonkeyz/xbox-emulator, commit
a618736df799d21d9a565d08893355fc3c96fdf5, GPL-3.0),
`crates/compat/d3d12_xs/src/console_slots_dev2.rs`,
`crates/compat/d3d12_xs/src/device_wrap.rs` and
`crates/compat/xgs-kmd-emu/src/lib.rs`. The ported part is the ABI: the 16-byte
reply layout (GPU clock in Hz, console type, Xbox One compute units), the
console-type numbers (Series S 4, Series X 5), the driver-level range, the
component location block (surface address plus two compression-metadata words)
and the placed-at-address argument order. All these slots sit at the
surrounding numbering that projects have already cross-confirmed (41, 48, 70,
71, 74, 75, 76 match this layer's labels). The GPU clocks are the reference
project's model, not a measured series value; the posted driver level is
stored without a KMD behind it, and placement is CPU-only address backing
(recorded in `docs/shortcuts.md`). Device slot 43 (`GetAdapterLuid`) is the
standard D3D12 method at that index and reports the console adapter's own LUID
(`crate::dxgi::console_objects::ADAPTER_LUID`). Tests are synthetic; the port
contains no title bytes.

## Shared object slots: private data, interface and name — 2026-12-04

Every D3D12.X object table now fills slots 3..6 from one helper
(`object::d3d12_object`): `GetPrivateData`, `SetPrivateData`,
`SetPrivateDataInterface`, `SetName`. DXGI objects use the DXGI order
(`set`, `set-interface`, `get`) through `object::dxgi_object`, matching
IDXGIObject rather than ID3D12Object; before this change the four console
DXGI tables left 3..5 as missing slots. The private-data store is the layer's
own keyed byte map (two-call `MORE_DATA` protocol), `SetName` only logs, and
`SetPrivateDataInterface` reports success without retaining the interface —
recorded in `docs/shortcuts.md`. Tests are synthetic and check the ordering on
the factory object.

## Console device gaps, multi-fence wait and placed-X2 — 2026-12-04

Device slots 31..=35 and 83, 85 and 88 now answer `E_NOTIMPL`, slot 40
(`SetStablePowerState`) answers `E_FAIL`, slot 84 (`WaitForFencesX`) registers a
multi-fence wait, and slot 45 (`CreatePlacedResourceX2`) expands a plain
description into the component shape and forwards it to slot 77. Sources:
`omonkeyz/xbox-emulator`
(https://github.com/omonkeyz/xbox-emulator, commit
a618736df799d21d9a565d08893355fc3c96fdf5, GPL-3.0),
`crates/compat/d3d12_xs/src/console_slots_dev2.rs`,
`crates/compat/d3d12_xs/src/device_console_fix.rs` and
`crates/compat/d3d12_xs/src/device_ext_a.rs`. The ported part is the ABI and
the observable answers: the slot numbers, `E_NOTIMPL`/`E_FAIL`, the multi-fence
argument order with flags bit 0 selecting "any fence", and the `0x40`-byte
component description whose word at `0x34` becomes `!(flags >> 22) & 2` and
whose word at `0x38` is zeroed when `flags` bit 22 marks a component.

Deliberately not ported: the reference's device shims that its own installer
applies only over its own stub defaults (slots 50, 53, 54, 64, 65, 69, 89) —
they are that project's guesses rather than observed console behavior — and its
console command-list slot map, which conflicts with this layer's
VIctory-derived list numbering. The multi-fence wait is a non-blocking
registration, like this layer's single-fence wait, and the component words are
produced but not consumed (both recorded in `docs/shortcuts.md`). Tests are
synthetic and touch no title bytes.

## Queue clock calibration — 2026-12-04

Console queue slot 17 (`GetClockCalibration`) now writes the GPU counter and
the CPU performance counter. Sources: `omonkeyz/xbox-emulator`
(https://github.com/omonkeyz/xbox-emulator, commit
a618736df799d21d9a565d08893355fc3c96fdf5, GPL-3.0),
`crates/compat/d3d12_xs/src/ts99.rs` (slot 17 calls the console clock and
returns `S_OK` regardless of the ioctl's outcome),
`crates/compat/xgs-kmd-emu/src/gpu_clock.rs` (a null output is skipped, both
tokens are 99.75 MHz GPU ticks derived from QPC and raw QPC ticks), and
`crates/compat/d3d12_xs/src/hw_tests.rs:886`, which pins the console slot
order: 16 is the 99.75 MHz frequency and 17 is the bracketed calibration.

The ported part is the ABI and the observable answers: slot 17 next to
frequency at 16, both outputs optional with `S_OK` in every case. The tick
base itself follows this layer's VIctory-derived clock (`crate::clock`): 100
MHz GPU ticks since process start and raw `QueryPerformanceCounter` ticks,
so calibration and timestamp frequency agree with each other. Changing the
frequency constant to the console's 99.75 MHz would move the proven VIctory
timing model and is not done here (recorded in `docs/shortcuts.md`). Tests
are synthetic.
