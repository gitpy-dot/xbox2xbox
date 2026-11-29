# Porting notes

Phase 0 has no platform port yet. Nothing from the reference is claimed working
in xbox2xbox. Reference projects are read-only study; nothing is copied without
owner decision and asset-policy checks. Baseline parity is VIctory-7900XTX
2026-11-26 per AGENTS.md; VIctory-NVIDIA is additional orientation, not parity
baseline. NVIDIA-specific DLSS/FSR/frame generation is not mandatory.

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

Phase 1 has begun: `x2x-pe` performs read-only AMD64 PE32+ inspection and
`x2x-loader::prepare` makes an inert copy without mapping or executing code.
`x2x inspect` reports image facts and `x2x census` lists imported DLLs without
starting the image. `x2x-shader` reads DXBC containers and the DXIL program
(including the Xbox `XDAT`/`xbop` wrapper); the GFX10 translator is phase 4.
Import-symbol enumeration, binding, Windows mapping, TLS redirection, crash
reporting, and the probe integration tests remain unfinished.
No game files, generated shader dumps, title-derived snippets, screenshots,
caches or logs are included. Known shortcuts are in [shortcuts.md](shortcuts.md).

## Imported implementation provenance

The DXBC container parser and DXIL/Xbox-wrapper parser in `x2x-shader`
(`src/dxbc.rs`, `src/dxil.rs`) are ports of the corresponding files from
`C:\Users\seant\Desktop\VIctory-7900XTX\crates\victory-shader`, read on
2026-11-29. They are GPL-3.0-or-later code from the VIctory project and retain
that licence through this GPL-3.0-or-later repository. The port contains no
title bytes or derived data; its tests construct synthetic containers only.
