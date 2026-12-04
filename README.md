# xbox2xbox

**A compatibility layer that runs Xbox Series X|S titles natively on Windows.**

The project targets mid-range Windows PCs with discrete GPUs with **6–8 GB of
VRAM**. The first gameplay performance target is **1080p at 30 FPS with ray
tracing off**. System RAM targets are **32 GB first, then 16 GB**. See the
[development roadmap](docs/roadmap.md) for milestones and acceptance tests.

[![HLE exports](https://torvaldsdev.github.io/xbox2xbox/badge-exports.svg)](https://torvaldsdev.github.io/xbox2xbox/progress.html)
[![GFX10 opcodes decoded](https://torvaldsdev.github.io/xbox2xbox/badge-shaders.svg)](https://torvaldsdev.github.io/xbox2xbox/progress.html)
[![D3D12.X methods](https://torvaldsdev.github.io/xbox2xbox/badge-gpu.svg)](https://torvaldsdev.github.io/xbox2xbox/progress.html)
[![console exports](https://torvaldsdev.github.io/xbox2xbox/badge-console.svg)](https://torvaldsdev.github.io/xbox2xbox/progress.html)
[![parity items](https://torvaldsdev.github.io/xbox2xbox/badge-parity.svg)](https://torvaldsdev.github.io/xbox2xbox/progress.html#subsystems)
[![titles running](https://torvaldsdev.github.io/xbox2xbox/badge-titles.svg)](https://torvaldsdev.github.io/xbox2xbox/progress.html)
[![implemented in 7 days](https://torvaldsdev.github.io/xbox2xbox/badge-week.svg)](https://torvaldsdev.github.io/xbox2xbox/history.html)

[![progress map](https://torvaldsdev.github.io/xbox2xbox/progress.svg)](https://torvaldsdev.github.io/xbox2xbox/progress.html)

[Progress](https://torvaldsdev.github.io/xbox2xbox/progress.html) · [History](https://torvaldsdev.github.io/xbox2xbox/history.html) · [Agent guide](AGENTS.md)

## About

xbox2xbox is a compatibility layer, not an emulator. The Xbox Series X|S CPU is
AMD Zen 2 — the same x86-64 architecture as a Windows PC — so a title's code runs
natively inside the host process, unmodified. xbox2xbox supplies the platform
underneath it: reimplemented system libraries, a D3D12.X graphics bridge over host
D3D12, a GFX10 (RDNA 2) shader translator to DXIL, and conversion of console asset
formats to host formats. There is no separate runtime process and no instruction
emulation.

The layer is general: everything except the title-specific crate is platform code
that must work with any Xbox Series title. Development is currently driven by one
title, but no platform fix may special-case it.

## Input

On Windows, the default virtual Xbox controller combines the keyboard and up to
four XInput controllers under one device ID. Set `X2X_ONE_PAD=0` to expose
the four controller slots separately and use the virtual pad only while no
controller is connected. Physical keyboard input requires a focused window
owned by x2x.

| Keyboard | Controller |
|---|---|
| Enter / Backspace / X / Y | A / B / X / Y |
| Esc / Tab | Menu / View |
| Arrow keys | D-pad |
| WASD / IJKL | Left / right stick |
| Q / E | Left / right shoulder |
| F / H | Left / right stick click |
| Z / C | Left / right trigger |

GameInput supplies keyboard and controller readings, device connection callbacks
and two-motor vibration through XInput. Physical controller and title acceptance
are pending.

## Status

**Platform foundations are implemented and CPU-tested; the project is not yet
playable.** The CLI provides read-only inspection, symbol census, shader
inspection/translation warm-up, synthetic replay, configuration checks and
map-only `x2x run`. The loader performs inert preparation, Windows mapping and
binding, title-DLL loading, TLS redirection, generated thunks, crash reporting
and thread lifecycle. `x2x run --execute` initializes the HLE runtime and can
start a caller-supplied image, but no game was launched during development.
The HLE registry, host policy, offline user/package/save paths, formats,
content-addressed pipeline cache and synthetic title/replay contracts have CPU
tests. The ACP decodes XMA into title PCM rings, and an opt-in XAudio2 smoke
confirmed that the Windows default output consumes decoded synthetic PCM.
Intro audio synchronization still needs a title run.
Opt-in host D3D12 smoke tests also passed on WARP and an AMD Radeon
RX 7600, covering device, heap, buffer and descriptor creation, plus empty
command-list submission and fence synchronization. A WARP-only smoke clears a
256-byte UAV buffer and verifies its readback. A real-GPU-only smoke draws a
synthetic three-vertex triangle into a 64x64 offscreen render target, copies it
to a readback buffer and verifies all 4096 pixels. It then copies a 60-byte
vertex payload from an upload buffer into a default-heap vertex buffer, binds
it through a real `POSITION`/`COLOR` input layout, draws again and verifies all
4096 pixels; it rejects WARP explicitly. `X2X_GPU_DRAW_VISIBLE=1` also opens a
512x512 synthetic Win32 window, presents a separate smaller triangle centered on
a black background and waits for the window to close. The offscreen readback
checks are unchanged. These smoke tests use synthetic data.

The separate `warp_draw_and_present` test forces software rendering, verifies
both draws and presents the resulting texture three times in a hidden window.
With both `X2X_D3D12_WARP=1` and `X2X_WARP_CLEAR=1`, a title run can display
full clears of its base plane through DXGI. This diagnostic does not execute
title draws. Menu acceptance remains open in [the roadmap](docs/roadmap.md).
The full VIctory-7900XTX SM 6.6 DXIL emitter is ported: vertex, pixel, compute
and mesh programs, user data, sampler and root bindings, heap descriptors,
wave64-on-wave32 handling, the BVH ray test and the `dxil.dll` validator
bridge. Beyond VIctory, a legacy ES+GS pair is paired into one SSA graph over
the indirect `s_setpc_b64` handover with scalar state carried across it, and
the pair's mesh reader — 21 triangles per 64-lane group, direct or split
across records — is emitted as SM 6.6 DXIL and validated by `dxil.dll`. The
pair's compute producer and D3D12 dispatch/mesh-PSO wiring are still pending
([roadmap](docs/roadmap.md)). Host-backed world rendering and real-title
acceptance remain incomplete. No
title is claimed playable. Tests use synthetic images and the project's own
probe. The architecture, contracts and roadmap are specified in
[AGENTS.md](AGENTS.md).
The badges above show the current `main` branch.
See [Progress](#progress-tracking) for what they count.

## How it works

| Crate | Role |
|-------|------|
| `x2x-core` | configuration, asset-policy guard, logging |
| `x2x-pe` | read-only PE32+ and import-library analysis |
| `x2x-loader` | map, bind and start the title image; TLS redirect; crash reporter |
| `x2x-hle` | console system APIs (`src/modules/`, one file per DLL), host pass-through policy |
| `x2x-gpu` | raw console COM device identity/base methods with typed missing slots; CPU-checked contracts; explicit Windows host device/queue/fence/list and renderer-port second view; console heap/resource ownership and allocation queries without host GPU resources; console command lists record accepted calls into a CPU log (slot, name, scalar arguments) that reset clears; CPU-only console descriptor heaps with RTV/DSV/CBV/SRV/UAV/placed/sampler view records and simple/ranged descriptor copies into title memory, copyable upload footprints for buffers and textures, root-signature, query-heap, command-signature and pipeline-state objects; console DXGI device/adapter/factory/output COM objects answering identity and enumeration queries, reporting the title memory split and one display mode (`X2X_DISPLAY_MODE` overrides its size); CPU frame pacing on `Instant` with per-kind ticks, absolute scheduling and an optional environment override (event offsets are ignored, no statistics are kept, and the reference's single-display drift is not fixed); remaining console methods and world rendering are incomplete |
| `x2x-shader` | console shader containers, GFX10 decode, SSA/structure/resource analysis and deterministic SM 6.6 DXIL for vertex, pixel, compute and mesh programs, plus the legacy ES+GS pair and its mesh reader |
| `x2x-formats` | texture tiling, BCPack BC1–BC7, XMA2, mono/multichannel Opus, zlib |
| `x2x-pipeline` | converter trait, content-addressed cache |
| `x2x-title` | the only place title-specific knowledge lives |
| `apps/x2x` | CLI: `inspect`, `census`, `lib-exports`, `shader-info`, `translate`, `shaders`, `warm`, `run`, `replay`, `config` |

## Progress tracking

The map above starts with seven subsystem bars. Each counts checklist items with
a linked test in the branch. The checklist lists acceptance criteria and goals
beyond parity. CI reports test results. Below the crate maps, one bar per title
counts that title's checklist of steps toward an accepted run; a step closes only
with a linked test, so a bar moves on evidence, never on code size. A title counts
as running only after an accepted run is recorded, so the title bars and the
**titles running** badge are separate signals.

Each treemap square is one item: green when implemented, amber when only a stub
body exists, grey when not present. A colour key under each map heading lists the
states in that section. The **parity items** badge counts the subsystem checklist
items with a linked test; the **titles running** badge counts titles with an
accepted run.

[Subsystem checklist](https://torvaldsdev.github.io/xbox2xbox/progress.html#subsystems)

The map also tracks average FPS, peak VRAM and peak RAM over time. Record
xbox2xbox runs in [`tools/performance_history.json`](tools/performance_history.json)
using the same scene, capture window, hardware and settings throughout. Add
each sample in date order with `date` (YYYY-MM-DD), the full `commit` SHA,
`fps`, `vram_gib` and `ram_gib`, and describe the run conditions in `scenario`
and `configuration`.
[Performance history](https://torvaldsdev.github.io/xbox2xbox/progress.html#performance)

The four coverage badges above measure the source tree; **parity items** and
**titles running** count the subsystem checklist and accepted title runs
described below, and **implemented in 7 days** is export growth over the week.

* **HLE exports** — the reference layer's declared console API surface
  ([`tools/hle_surface.txt`](tools/hle_surface.txt)) against
  [`crates/x2x-hle/src/modules`](crates/x2x-hle/src/modules). An export is
  *implemented* when our `hle_export!(Name)` body is not a stub (a stub only
  returns `E_NOTIMPL`, calls `missing`, or is `unimplemented!`/`todo!`). The total
  is the reference surface, so the whole planned surface shows as todo until it
  lands; it is not the count of every function the console DLLs export.
* **GFX10 opcodes decoded** — the decoder tables in
  [`crates/x2x-shader/src/gfx10`](crates/x2x-shader/src/gfx10) against the AMD
  RDNA 1 + RDNA 2 instruction list ([`tools/rdna_isa.txt`](tools/rdna_isa.txt)).
  Decoded means the decoder recognizes the opcode; it does not mean the translation
  to DXIL is implemented or correct.
* **D3D12.X methods** — the reference layer's exposed vtable surface
  ([`tools/d3d12x_surface.txt`](tools/d3d12x_surface.txt)) against the slots wired
  to real functions in [`crates/x2x-gpu/src`](crates/x2x-gpu/src). A method is
  implemented when its slot calls a real function; the base object methods count
  too. A slot left unwired logs and fails, so it counts as not implemented. The
  total is the reference surface, so the whole planned surface shows as todo until
  it lands. Object ownership may be split across files: `console_<module>.rs`
  counts toward the surface module, and object-kind names are normalized to the
  reference prefixes (`DescriptorHeap` → `descriptor_heap`, and so on). Wired means
  the slot calls a real function; it does not mean the
  method's GPU behavior is complete or correct.
* **Console exports** — the console-only export-name surface of the console OS
  DLLs from [`omonkeyz/xbox-emulator`](https://github.com/omonkeyz/xbox-emulator)
  (GPL-3.0, commit `a618736`): every export a same-named PC System32 DLL lacks.
  The datasets hold names only and are committed as the same git blobs in
  [`tools/progress/data`](tools/progress/data) under the recorded owner exception.
  An export counts as implemented when our HLE implements an export of that exact
  name. A square is lighter when one of the dataset's analysed titles (Fortnite,
  Minecraft, Terraria, Trackmania, XDefiant) imports it; the shading never changes
  the count.

[`tools/progress.py`](tools/progress.py) renders the badges, the treemap and
[`progress.html`](https://torvaldsdev.github.io/xbox2xbox/progress.html);
[`tools/progress_history.py`](tools/progress_history.py) renders one point per UTC
day for [`history.html`](https://torvaldsdev.github.io/xbox2xbox/history.html).
GitHub Actions publishes `main` at the site root and every branch under
`branches/<branch>` on relevant pushes, and refreshes the rolling history daily.
Pull requests that touch the measured sources get a delta report. Run
`python tools/progress.py target/progress` to generate the badges and map for the
branch currently checked out.

## Building

A Rust toolchain and the Visual Studio Build Tools ("Desktop development with
C++" workload, for the MSVC linker and Windows SDK) are required for the pinned
target. Tests use synthetic fixtures and require neither a game nor a GPU. On a
machine without MSVC Build Tools, an installed GNU host toolchain can run the
CPU-only suite for development, but it does not replace the MSVC CI checks.
The build and test instructions live in [AGENTS.md](AGENTS.md).

## Legal

This project is intended for interoperability, research, preservation and
compatibility. It does not include, distribute or require copyrighted game
software, firmware, cryptographic keys or proprietary libraries. No game-derived
asset is committed to this repository; users supply their own legally obtained
titles and are responsible for complying with applicable laws and license terms.

xbox2xbox is an independent project and is not affiliated with, authorized or
endorsed by Microsoft Corporation. "Xbox" is a trademark of Microsoft Corporation.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).

The texture, BCPack, XMA2 and pipeline-cache implementations are ported from
the GPL-3.0-or-later VIctory-7900XTX `victory-formats`/`victory-pipeline` code.
The raw D3D12.X object/device ABI and its HLE bridge are ported from
`victory-gpu`/`victory-hle`. Upstream attribution and license notices are
retained in those modules. Texture swizzle patterns follow AMD addrlib (MIT),
and the XMA2 Huffman/level tables follow FFmpeg
(LGPL-2.1-or-later, used under GPL-3.0-or-later). Third-party dependencies
retain their own licenses. The approved BCPack table blob is the separate,
documented exception in [docs/asset-policy.md](docs/asset-policy.md).
