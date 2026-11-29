# Replay

Replay is **not implemented** in phase 0. There is no record/replay harness, no
`x2x replay`, no capture format, no GPU truth tool, and no synthetic replay test
yet. `tests/replay` is a placeholder. Nothing is claimed to record or reproduce
a frame. No replay captures are in this repository; any future captures stay
outside the repo. No real GPU run is implied.

Target later (AGENTS.md; not implemented): diagnostics build; record one frame's
D3D12 work + memory; replay without title; timings; `--pixel`, `--diverge`,
`--upcopies`, `--compare`, `--skip-shader`, `--retranslate`; synthetic
`tests/replay` with byte comparison; no GPU/game needed for replay unit tests;
known GPU-safety cautions apply. Real-GPU runs require user consent.

Known simplifications are listed in [shortcuts.md](shortcuts.md).
