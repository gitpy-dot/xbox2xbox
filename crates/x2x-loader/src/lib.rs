//! Starts the original x86-64 code of a title natively, inside our process.
//!
//! The work: prepare a slightly edited copy of the image, load it as a real
//! module, bind every import through our resolver, redirect static TLS
//! accesses, then run TLS callbacks and the entry point on a thread of the
//! size the image asks for. Unhandled exceptions and GPU failures go to
//! `crashes.log` as `module+rva` with a stack.
//!
//! Built out in phase 1 (see AGENTS.md).
