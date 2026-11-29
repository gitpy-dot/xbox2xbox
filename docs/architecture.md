# Architecture

xbox2xbox is a Windows Xbox Series X|S compatibility layer. The goal is to run
ordinary x86-64 title code natively inside our process and provide the platform
underneath it. We are in **phase 1: read-only PE inspection and inert image
preparation**, not a playable title.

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
| `apps/x2x` | `inspect` facts and DLL-level `census`, both non-executing |
| `x2x-pe` | read-only AMD64 PE32+ headers, sections and import DLL names |
| `x2x-loader` | pure inert-copy preparation; map/bind/TLS/crash reporting not implemented |
| `x2x-hle` | role documented; console APIs/host policy not implemented |
| `x2x-gpu` | role documented; D3D12.X/host D3D12 not implemented |
| `x2x-shader` | role documented; GFX10/DXIL translation not implemented |
| `x2x-formats` | role documented; texture/BCPack/XMA/Opus/zlib not implemented |
| `x2x-pipeline` | role documented; converter/cache not implemented |
| `x2x-title` | role documented; GTA VI/build/sites not implemented; platform crates stay title-agnostic |
| `tests/fixtures/probe` | own synthetic probe title fixture; no game data |
| `tests/replay` | placeholder; replay harness not implemented |
| `scripts/play.ps1` | honest phase-0 placeholder; does not launch a title |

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
| `tests/replay` | synthetic replay tests; target, currently placeholder |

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

This is **target behavior**, not implemented in phase 0.

## Console model target

Series X default; Series S selectable. See AGENTS.md section 4.6 for memory/CU
numbers. Title hooks are per-build sites under x2x-title; title code is not
patched except loader preparation described in AGENTS.md section 5.3. Network
for titles is offline by design. None of this is claimed working yet.

## Verification

No GPU or game data is required for the test suite. Current checks:
`cargo fmt --all --check`, both clippy configurations, `cargo test --workspace`,
`cargo test --workspace --all-features`, `cargo xtask policy`.
