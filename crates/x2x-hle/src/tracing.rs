//! Local facade for the logging macros used by the adapted modules.

#[allow(unused_imports)]
pub(crate) use crate::{debug, error, info, trace, warn};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Level(u8);

impl Level {
    pub const TRACE: Self = Self(0);
    pub const DEBUG: Self = Self(1);
    pub const INFO: Self = Self(2);
    pub const WARN: Self = Self(3);
    pub const ERROR: Self = Self(4);
}

pub fn enabled(level: Level) -> bool {
    matches!(level, Level::INFO | Level::WARN | Level::ERROR)
}
