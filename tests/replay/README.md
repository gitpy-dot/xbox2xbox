# Synthetic replay tests

The synthetic frame record/replay model lives in
`crates/x2x-title/src/replay.rs`; its public-contract tests are in
`crates/x2x-title/tests/replay.rs`. It verifies ordered CPU memory commands,
stable serialization, restoration of initial memory, and byte-for-byte result
comparison. It uses no GPU and no title data.

This is **not** D3D12 capture/replay. GPU command recording, submission timing,
`--pixel`, divergence experiments, and the `x2x replay` CLI remain future work;
see [../../docs/replay.md](../../docs/replay.md) and
[../../docs/shortcuts.md](../../docs/shortcuts.md).

No game data, captures, screenshots, shader dumps, or title-derived snippets
belong here.
