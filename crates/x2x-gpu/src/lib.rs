//! D3D12.X on host D3D12.
//!
//! Console GPU addresses are CPU addresses (unified memory), command lists
//! are recorded from code inlined in the title, and resources, descriptors,
//! root signatures and pipelines mirror the console's model. Later phases add
//! title memory by raw address, shadow copies, the renderer ports, the
//! pipeline book and frame replay.
//!
//! Built out from phase 4 (see AGENTS.md).
