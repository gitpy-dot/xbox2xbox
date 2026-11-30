//! Minimal logging facade used while the phase-two lockfile remains frozen.
//!
//! The facade consumes tracing-style structured fields without formatting them.
//! Static messages and ordinary format arguments are retained. Full `tracing`
//! integration belongs with the loader/runtime dependency wiring.

#[doc(hidden)]
#[macro_export]
macro_rules! __x2x_log {
    ($level:ident, target: $target:literal, $($rest:tt)*) => {
        $crate::__x2x_log!($level, $($rest)*)
    };
    ($level:ident, ?$value:expr $(, $($rest:tt)*)?) => {{
        let _ = &$value;
        $crate::__x2x_log!($level, $($($rest)*)?);
    }};
    ($level:ident, %$value:expr $(, $($rest:tt)*)?) => {{
        let _ = &$value;
        $crate::__x2x_log!($level, $($($rest)*)?);
    }};
    ($level:ident, $name:ident = %$value:expr $(, $($rest:tt)*)?) => {{
        let _ = &$value;
        $crate::__x2x_log!($level, $($($rest)*)?);
    }};
    ($level:ident, $name:ident = ?$value:expr $(, $($rest:tt)*)?) => {{
        let _ = &$value;
        $crate::__x2x_log!($level, $($($rest)*)?);
    }};
    ($level:ident, $name:ident = $value:expr $(, $($rest:tt)*)?) => {{
        let _ = &$value;
        $crate::__x2x_log!($level, $($($rest)*)?);
    }};
    ($level:ident, $name:ident $(, $($rest:tt)*)?) => {{
        let _ = &$name;
        $crate::__x2x_log!($level, $($($rest)*)?);
    }};
    ($level:ident, $message:literal $(, $arg:expr)* $(,)?) => {
        eprintln!("x2x-hle: {}: ", stringify!($level));
        eprintln!($message $(, $arg)*)
    };
}

#[macro_export]
macro_rules! info {
    ($($args:tt)*) => {{
        if $crate::tracing::enabled($crate::tracing::Level::INFO) {
            $crate::__x2x_log!(info, $($args)*);
        }
    }};
}

#[macro_export]
macro_rules! debug {
    ($($args:tt)*) => {{
        if $crate::tracing::enabled($crate::tracing::Level::DEBUG) {
            $crate::__x2x_log!(debug, $($args)*);
        }
    }};
}

#[macro_export]
macro_rules! trace {
    ($($args:tt)*) => {{
        if $crate::tracing::enabled($crate::tracing::Level::TRACE) {
            $crate::__x2x_log!(trace, $($args)*);
        }
    }};
}

#[macro_export]
macro_rules! warn {
    ($($args:tt)*) => {{
        if $crate::tracing::enabled($crate::tracing::Level::WARN) {
            $crate::__x2x_log!(warn, $($args)*);
        }
    }};
}

#[macro_export]
macro_rules! error {
    ($($args:tt)*) => {{
        if $crate::tracing::enabled($crate::tracing::Level::ERROR) {
            $crate::__x2x_log!(error, $($args)*);
        }
    }};
}
