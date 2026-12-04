# Architecture

xbox2xbox is a Windows Xbox Series X|S compatibility layer. The goal is to run
ordinary x86-64 title code natively inside our process and provide the platform
underneath it. Platform foundations and synthetic CPU contracts are implemented;
the project is not yet playable. Synthetic GPU smoke tests verify host D3D12
operations. The target is a mid-range Windows PC with a discrete GPU with
6–8 GB of VRAM and eventually 16 GB of RAM. See the [roadmap](roadmap.md)
for staged validation at 8 and 6 GB VRAM and 32 and 16 GB RAM.

## Data boundary

User game files live outside the repository. Derived caches, converted data,
saves, logs and crash dumps live outside the source tree in configured data/cache
directories. The `.x2x-root` marker identifies the source tree;
`x2x-core::ensure_outside_repo` is the runtime guard for derived-data writers.
The asset policy in [asset-policy.md](asset-policy.md) is authoritative.

## Current implementation

| Area | Current state |
|------|---------------|
| `x2x-core` | config, `ensure_outside_repo`, tracing initialization, tests |
| `xtask` | asset policy (`policy`, `--staged`), `install-hooks`, pre-commit hook |
| `apps/x2x` | `inspect`, symbol-level `census`, `lib-exports`, `shader-info`, translation/cache warm-up, synthetic `replay`, `config`, and map-only/opt-in `run` |
| `x2x-pe` | read-only AMD64 PE32+ headers, sections, import symbols/IAT slots, delay imports, exports, TLS, CodeView and COFF import libraries |
| `x2x-loader` | inert preparation plus Windows map/bind, title DLLs, TLS redirect, thunks, crash reporting and thread lifecycle; synthetic probe tests |
| `x2x-hle` | console API registry, host policy, runtime context, offline user/package/save paths and related synthetic tests; remaining API surface is tracked by census |
| `x2x-gpu` | CPU-checked object, descriptor-heap/view/copy, root-signature, query-heap, command-signature, pipeline-state, title-memory, indirect, port and relay contracts; host D3D12/world backend incomplete |
| `x2x-shader` | DXBC/DXIL and Xbox `XDAT`/`xbop` readers, GFX10 decode, SSA, EXEC structuring and resource plans; complete DXIL lowering incomplete |
| `x2x-formats` | texture layouts/copies, BCPack, XMA2, bounded zlib and Opus with synthetic tests |
| `x2x-pipeline` | deterministic `Converter`, framed BLAKE3 keys, outside-repo checks and atomic cache publication |
| `x2x-title` | empty build registry; BLAKE3 lookup, startup-archive gate, PE-aware typed site resolution, synthetic SGD5 framing and CPU replay model |
| `tests/fixtures/probe` | own synthetic probe title fixture; no game data |
| `tests/replay` | synthetic replay tests run from `x2x-title`; no GPU or D3D12 replay claimed |
| `scripts/play.ps1` | validated launcher settings with `-WhatIf`; not executed in this development session |

### Software presentation diagnostic

The lifecycle hooks publish a top-level window only when both WARP and
clear output are explicitly enabled. The console list resolves full RTV
clears to resource serials while descriptors are live. Submissions retain
immutable command generations across reset and respect queue ordering.
At PresentX, a matching base-plane clear creates or reuses a WARP target.
The direct queue clears the texture, copies it into the current DXGI buffer,
restores both states and waits for completion before presenting. No hardware
fallback exists in this path. Draws still contribute only to queue statistics.

## Target architecture

```
 user files outside repo                 xbox2xbox
 ----------------------                  ---------
 title assets -> x2x-pipeline + x2x-title
                 (x2x-formats, x2x-shader)
                         |
                         v
                 cache_dir: derived data
                         |
 title executable -> x2x-loader ---------> native x86-64 title code
                     prepare/map/bind        |
                                             v
                                          x2x-hle -> host Windows shared APIs
                                             | D3D12.X
                                             v
                                          x2x-gpu -> host D3D12
                                             |
                                             v
                                          x2x-shader <-> cache_dir
```

Shaders are translated from bytes passed at pipeline creation, wherever the
title loaded them. Offline `x2x shaders` / `x2x translate --cache` / `x2x warm`
are warm-ups for the same cache, not a separate path.

## Crates and dependency direction

| Crate | Role |
|-------|------|
| `x2x-core` | config, asset-policy guard, logging |
| `x2x-pe` | read-only PE32+ and COFF import-library analysis |
| `x2x-loader` | prepare, map, bind, title DLLs, TLS redirect, crash reporting |
| `x2x-hle` | console APIs, host pass-through policy, offline/user/package/save areas |
| `x2x-gpu` | D3D12.X objects, command lists, memory, host D3D12, ports/replay diagnostics |
| `x2x-shader` | Xbox GFX10 containers -> SM 6.6 DXIL |
| `x2x-formats` | texture tiling, BCPack, XMA, Opus, zlib |
| `x2x-pipeline` | `Converter`, content-addressed cache |
| `x2x-title` | title-specific formats, build IDs, hook/port sites |
| `apps/x2x` | CLI |
| `xtask` | asset policy, hooks |
| `tests/fixtures/probe` | own synthetic probe title |
| `tests/replay` | synthetic replay tests hosted by `x2x-title` |

Dependency direction: `core` is used by all; `pe <- loader`;
`loader <- hle`; `gpu <- hle`; `shader <- gpu`; `formats <- pipeline, shader, title`;
`pipeline <- title, CLI`; `title <- CLI`. No cycles. Platform crates do not
depend on `x2x-title`, and no `if this is GTA VI` outside `x2x-title`.

## Import resolution target

For every `dll!function`, order is:

1. `x2x-hle::modules` override, always wins;
2. host function if `HostPolicy` allows that DLL;
3. title-shipped DLL export if not served above;
4. generated unimplemented stub naming the import.

This order is implemented by the loader resolver. The HLE registry and host
policy are supplied by `x2x-hle`; title execution remains opt-in through
`run --execute`.

## Console model target

Series X default; Series S selectable. See AGENTS.md section 4.6 for memory/CU
numbers. Title hooks are per-build sites under x2x-title; title code is not
patched except loader preparation described in AGENTS.md section 5.3. Network
for titles is offline by design. None of this is claimed working yet.

## Verification

No GPU or game data is required for the test suite. Current checks:
`cargo fmt --all --check`, both clippy configurations, `cargo test --workspace`,
`cargo test --workspace --all-features`, `cargo xtask policy`.
