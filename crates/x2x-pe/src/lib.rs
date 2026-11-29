//! Read-only PE32+ analysis and COFF import-library parsing.
//!
//! Titles on Xbox Series are ordinary x86-64 PE32+ images, so one parser
//! serves titles, console system DLLs and host binaries. Nothing here ever
//! modifies an image; patching lives in `x2x-loader`, which uses raw offsets
//! reported by `layout`.
//!
//! Built out in phase 1 (see AGENTS.md).
