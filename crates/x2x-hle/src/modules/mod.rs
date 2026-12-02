//! Implementations, one module per area of the console API.
//!
//! Add an API with an exact `extern "system"` name and register it through
//! `hle_export!`. The registry is code-only and census can inspect it without
//! loading a title or touching a GPU.

#[cfg(windows)]
pub mod apu;
pub mod audio;
pub mod d3d12x;
pub mod display;
pub mod dsp;
pub mod dstorage;
pub mod fidelityfx;
#[cfg(windows)]
pub mod files;
pub mod gameinput;
pub mod kernel;
#[cfg(windows)]
pub mod lifecycle;
#[cfg(windows)]
pub mod media;
#[cfg(windows)]
pub mod net;
pub mod rpcrt4;
pub mod speech;
pub mod storage;
pub mod xasync;
pub mod xg;
pub mod xgame;
pub mod xgameruntime;
pub mod xgamesave;
pub mod xgameui;
#[cfg(windows)]
pub mod xmem;
pub mod xnetworking;
pub mod xpackage;
pub mod xstore;
pub mod xsystem;
pub mod xuser;

use crate::HleModule;

pub(crate) fn all() -> Vec<HleModule> {
    let mut all = vec![
        kernel::module(),
        xgameruntime::module(),
        rpcrt4::module(),
        xsystem::module(),
        audio::module(),
        d3d12x::module(),
        dsp::module(),
        dstorage::module(),
        gameinput::module(),
        xg::module(),
        // `speech` is a QueryApiImpl provider, not a direct-export DLL.
    ];
    #[cfg(windows)]
    all.extend([
        apu::module(),
        files::module(),
        lifecycle::module(),
        media::module(),
        net::module(),
        xmem::module(),
    ]);
    // Without a PC provider, the title's own console loader DLL remains the
    // resolver's third choice instead of being shadowed by a NO_PROVIDER shim.
    if fidelityfx::serving() {
        all.push(fidelityfx::module());
    }
    all
}
