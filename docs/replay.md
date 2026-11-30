# Replay

A deterministic **synthetic CPU model** is implemented in
`crates/x2x-title/src/replay.rs`, with public-contract tests in
`crates/x2x-title/tests/replay.rs` and a pointer in `tests/replay/README.md`.
It records ordered synthetic memory commands and final bytes, serializes them,
restores initial memory on every replay, and compares every result byte. No GPU
or game data is required.

This is not D3D12 capture/replay. There is no `x2x replay` CLI, GPU command
capture, submission timing, `--pixel`, `--diverge`, `--upcopies`, `--compare`,
`--skip-shader`, or `--retranslate` implementation. Real captures remain
outside the repository, and real-GPU runs require user consent.

The target remains a diagnostics build that records one frame's D3D12 work and
memory, replays it without the title, reports timings, and supports the
experiments above. The known GPU-safety cautions in AGENTS.md apply.

Known simplifications are listed in [shortcuts.md](shortcuts.md).
