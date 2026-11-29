# Known simplifications

This list is intentionally not empty. Every transferred `shortcut:` and every
conscious simplification must be recorded: what is simplified, why acceptable
now, what breaks when it stops being acceptable. Phase 0 hides nothing.

| Area | Simplification now | Why acceptable now | Breaks / next requirement |
|------|--------------------|--------------------|---------------------------|
| Phase | repository skeleton only | phase 0; no platform claim | do not claim playable/parity |
| `apps/x2x` | `inspect` and DLL-level `census` only; no run/translate/replay | read-only phase-1 inspection is independently useful | symbol-level classification and later commands |
| `x2x-pe` | only AMD64 PE32+ headers, sections and DLL names; no symbols, delay imports, exports, TLS or COFF libraries | gives the loader safe immutable input before its resolver exists | full `ImageInfo` surface and strict malformed-image coverage |
| `x2x-loader` | only pure preparation; no Windows map/bind/TLS redirect/stubs/crash reporter/threads | no title code is ever run by this increment | complete loader, without title code patching |
| `x2x-hle` | no APIs yet | phase 1+ | `hle_export!`, `HostPolicy`, offline user, licenses, packages, crash-safe saves, net offline |
| `x2x-gpu` | no D3D12.X yet | phase 4/5 | title memory directory, shadow copies, bindless, indirect, pipelines, ports, replay; no hardware claims |
| `x2x-shader` | DXBC/DXIL container readers only; no GFX10 decode, IR, structure, resource or emit | container layout is needed before the translator and is testable on synthetic containers | phase 4: exact console float semantics; no silent FMA/precision changes; cache keyed by translator version |
| `x2x-formats` | no format code yet | phase 3 | tiling, BCPack + exception tables, XMA, Opus verified, zlib-rs; pure byte->byte modules |
| `x2x-pipeline` | no converter/cache yet | phase 3 | `Converter`, content-addressed cache, deterministic, versioned |
| `x2x-title` | empty; `KNOWN_BUILDS` target empty | no title exe supplied; no game data | per-build BLAKE3, sites, sgd5, pipeline book; no `if GTA VI` outside |
| `tests/fixtures/probe` | only skeleton probe; loader tests not yet using it | phase 1 | own probe imports/TLS/threads/crash; no real title |
| `tests/replay` | README placeholder | replay not implemented | synthetic frame record/replay, byte comparison, no GPU/game |
| `scripts/play.ps1` | explicit phase-0 failure; does not launch | `x2x run` absent | phase 3+ safe launcher settings; no GPU without consent |
| References | read-only clones ignored; not copied | study only | never weaken policy/asset rules; no game bytes |
| BCPack | no tables added in phase 0 | not needed | single exception only after owner confirms transfer |
