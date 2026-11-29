//! Implementations of the console system API surface.
//!
//! One module per DLL under `modules/`. Import resolution order: our
//! implementation first, then a host function when `HostPolicy` allows it,
//! then a DLL the title ships, then a generated stub that names the import
//! when called.
//!
//! Built out from phase 2 (see AGENTS.md).
