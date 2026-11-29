# Known simplifications

This list is intentionally not empty. Every transferred `shortcut:` and every
conscious simplification must be recorded: what is simplified, why acceptable
now, what breaks when it stops being acceptable. Phase 0 hides nothing.

| Area | Simplification now | Why acceptable now | Breaks / next requirement |
|------|--------------------|--------------------|---------------------------|
| Phase | repository skeleton only | phase 0; no platform claim | do not claim playable/parity |
| `apps/x2x` | only logging + version line; no `inspect/census/translate/run/replay` | CLI arrives with subsystems | phase 1+ commands |
| `x2x-pe` | role docs only | parser not started | PE32+ `ImageInfo/SectionInfo/Import*`, `layout`, `implib`, `Unsupported/Malformed`, never modify |
| `x2x-loader` | role docs only | loader not started | `prepare`, map DLLs, bind, TLS redirect, stubs, crash reporter, threads; no title code patching |
| `x2x-hle` | no APIs yet | phase 1+ | `hle_export!`, `HostPolicy`, offline user, licenses, packages, crash-safe saves, net offline |
| `x2x-gpu` | no D3D12.X yet | phase 4/5 | title memory directory, shadow copies, bindless, indirect, pipelines, ports, replay; no hardware claims |
| `x2x-shader` | no GFX10/DXIL yet | phase 4 | exact console float semantics; no silent FMA/precision changes; cache keyed by translator version |
| `x2x-formats` | no format code yet | phase 3 | tiling, BCPack + exception tables, XMA, Opus verified, zlib-rs; pure byte->byte modules |
| `x2x-pipeline` | no converter/cache yet | phase 3 | `Converter`, content-addressed cache, deterministic, versioned |
| `x2x-title` | empty; `KNOWN_BUILDS` target empty | no title exe supplied; no game data | per-build BLAKE3, sites, sgd5, pipeline book; no `if GTA VI` outside |
| `tests/fixtures/probe` | only skeleton probe; loader tests not yet using it | phase 1 | own probe imports/TLS/threads/crash; no real title |
| `tests/replay` | README placeholder | replay not implemented | synthetic frame record/replay, byte comparison, no GPU/game |
| `scripts/play.ps1` | explicit phase-0 failure; does not launch | `x2x run` absent | phase 3+ safe launcher settings; no GPU without consent |
| References | read-only clones ignored; not copied | study only | never weaken policy/asset rules; no game bytes |
| BCPack | no tables added in phase 0 | not needed | single exception only after owner confirms transfer |
