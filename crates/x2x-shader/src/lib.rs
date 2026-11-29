//! Console shaders to host shaders.
//!
//! A title shader is a DXBC container whose DXIL part may carry console
//! additions around LLVM bitcode; the GFX10 program inside is decoded into
//! one-instruction-per-`Inst` SSA, structured, range-checked, traced to root
//! parameters and emitted as SM 6.6 DXIL. Accuracy is the contract: console
//! float behavior is pinned by tests next to the emitter.
//!
//! Built out from phase 4 (see AGENTS.md).
