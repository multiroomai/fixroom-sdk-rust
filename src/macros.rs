//! `fixroom::info!("checkout done", order_id = id, "payment.provider" => "stripe")`.
//!
//! Each level macro takes a message (any `Into<String>`, e.g. a `format!`)
//! and then attributes:
//!
//! - `key = value`: any `serde::Serialize` value (numbers, strings, `Option`s,
//!   your own `#[derive(Serialize)]` types);
//! - `"dotted.key" => value`: the same, for keys that are not identifiers;
//! - `key = %value` / `"key" => %value`: by its `Display` (errors, ids);
//! - `key = ?value` / `"key" => ?value`: by its `Debug`.
//!
//! `logger: <expr>,` first logs through that [`Logger`](crate::Logger)
//! instead of the global client.

/// Logs at `trace`. See the [crate docs](crate) for the attribute syntax.
#[macro_export]
macro_rules! trace {
    ($($arg:tt)+) => { $crate::__fixroom_log!($crate::Level::Trace, $($arg)+) };
}

/// Logs at `debug`: `fixroom::debug!("cache miss", key = %key)`.
#[macro_export]
macro_rules! debug {
    ($($arg:tt)+) => { $crate::__fixroom_log!($crate::Level::Debug, $($arg)+) };
}

/// Logs at `info`: `fixroom::info!("checkout done", order_id = id, total = 12.5)`.
#[macro_export]
macro_rules! info {
    ($($arg:tt)+) => { $crate::__fixroom_log!($crate::Level::Info, $($arg)+) };
}

/// Logs at `warn`: `fixroom::warn!("slow query", ms = 1200)`.
#[macro_export]
macro_rules! warn {
    ($($arg:tt)+) => { $crate::__fixroom_log!($crate::Level::Warn, $($arg)+) };
}

/// Logs at `error`: `fixroom::error!("payment failed", error = %err)`. To send
/// an error with its stack and causes, use [`capture_error`](crate::capture_error).
#[macro_export]
macro_rules! error {
    ($($arg:tt)+) => { $crate::__fixroom_log!($crate::Level::Error, $($arg)+) };
}

/// Logs at `fatal`. It only logs.
#[macro_export]
macro_rules! fatal {
    ($($arg:tt)+) => { $crate::__fixroom_log!($crate::Level::Fatal, $($arg)+) };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __fixroom_log {
    ($level:expr, logger: $logger:expr, $message:expr $(, $($attrs:tt)*)?) => {{
        #[allow(unused_mut)]
        let mut attributes = $crate::__private::Map::new();
        $($crate::__fixroom_attrs!(attributes, $($attrs)*);)?
        $crate::__private::log_to(&$logger, $level, $message, attributes)
    }};
    ($level:expr, $message:expr $(, $($attrs:tt)*)?) => {{
        #[allow(unused_mut)]
        let mut attributes = $crate::__private::Map::new();
        $($crate::__fixroom_attrs!(attributes, $($attrs)*);)?
        $crate::__private::log($level, $message, attributes)
    }};
}

#[doc(hidden)]
#[macro_export]
macro_rules! __fixroom_attrs {
    ($map:ident $(,)?) => {};
    ($map:ident, $key:ident = %$value:expr $(, $($rest:tt)*)?) => {
        $map.insert(::std::string::String::from(::std::stringify!($key)), $crate::__private::display(&$value));
        $($crate::__fixroom_attrs!($map, $($rest)*);)?
    };
    ($map:ident, $key:ident = ?$value:expr $(, $($rest:tt)*)?) => {
        $map.insert(::std::string::String::from(::std::stringify!($key)), $crate::__private::debug(&$value));
        $($crate::__fixroom_attrs!($map, $($rest)*);)?
    };
    ($map:ident, $key:ident = $value:expr $(, $($rest:tt)*)?) => {
        $map.insert(::std::string::String::from(::std::stringify!($key)), $crate::__private::value(&$value));
        $($crate::__fixroom_attrs!($map, $($rest)*);)?
    };
    ($map:ident, $key:literal => %$value:expr $(, $($rest:tt)*)?) => {
        $map.insert(::std::string::String::from($key), $crate::__private::display(&$value));
        $($crate::__fixroom_attrs!($map, $($rest)*);)?
    };
    ($map:ident, $key:literal => ?$value:expr $(, $($rest:tt)*)?) => {
        $map.insert(::std::string::String::from($key), $crate::__private::debug(&$value));
        $($crate::__fixroom_attrs!($map, $($rest)*);)?
    };
    ($map:ident, $key:literal => $value:expr $(, $($rest:tt)*)?) => {
        $map.insert(::std::string::String::from($key), $crate::__private::value(&$value));
        $($crate::__fixroom_attrs!($map, $($rest)*);)?
    };
}
