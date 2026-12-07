//! Send logs, errors and panics from Rust apps to a Fixroom project.
//!
//! ```no_run
//! let _guard = fixroom::init(
//!     fixroom::Options::new(std::env::var("FIXROOM_KEY").unwrap_or_default(), "https://fixroom.example.com")
//!         .service("checkout-api")
//!         .release(env!("CARGO_PKG_VERSION")),
//! );
//!
//! fixroom::info!("order placed", order_id = 42, "payment.provider" => "stripe");
//!
//! if let Err(error) = std::fs::read_to_string("missing.toml") {
//!     fixroom::capture_error(&error, [("path", "missing.toml")]);
//! }
//! // Dropping the guard sends what is queued (within 2 s) and stops the worker.
//! ```
//!
//! Logging never blocks on the network and never panics into the app:
//! records go into a bounded queue that one background thread sends in
//! batches. See `proto/sdk.md` in the Fixroom repository for the contract
//! every Fixroom SDK follows.
//!
//! Features (none by default): `tracing` adds `fixroom::tracing::layer()`, a
//! `tracing_subscriber` layer; `log` adds `fixroom::log::init()`, a
//! `log::Log` logger.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::sync::RwLock;
use std::time::Duration;

mod client;
mod exception;
mod logger;
mod macros;
mod options;
mod panic;
mod record;
mod value;

#[cfg(feature = "log")]
pub mod log;
#[cfg(feature = "tracing")]
pub mod tracing;

pub use client::{Client, Stats};
pub use logger::Logger;
pub use options::{BeforeSend, Options};
pub use record::{
    Exception, Feedback, FeedbackError, FeedbackResult, Level, ParseLevelError, Record, User,
};
pub use value::{value, Attributes, IntoAttributes};

/// Re-exported so attributes can be written with `fixroom::json!`.
pub use serde_json::{json, Map, Value};

/// `sdk.name` in every request.
pub const SDK_NAME: &str = "fixroom-rust";
/// `sdk.version` in every request: this crate's version.
pub const SDK_VERSION: &str = env!("CARGO_PKG_VERSION");

/// How long the guard waits for the last records when it is dropped.
const EXIT_FLUSH: Duration = Duration::from_secs(2);

static GLOBAL: RwLock<Option<Client>> = RwLock::new(None);

/// Starts the SDK: makes a [`Client`], installs it as the global client the
/// free functions, macros and integrations log through, and (with
/// `capture_panics`) reports panics. Keep the returned guard alive for as long
/// as the app runs, typically as `let _guard` at the top of `main`: dropping
/// it sends what is queued, within 2 s, and stops the worker.
///
/// Missing `key` or `host` leaves a client that does nothing, with one
/// warning on stderr. Calling `init` again replaces the global client.
pub fn init(options: Options) -> Guard {
    let capture_panics = options.capture_panics;
    let client = Client::new(options);
    if client.is_enabled() && capture_panics {
        panic::install();
    }
    let previous = {
        let mut global = GLOBAL
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        global.replace(client.clone())
    };
    if let Some(previous) = previous {
        previous.close(EXIT_FLUSH);
    }
    Guard { client }
}

/// Returned by [`init`]. Dropping it sends what is queued (within 2 s), stops
/// the worker, and removes the global client, like Sentry's guard.
#[must_use = "dropping the guard stops the SDK at once; keep it as `let _guard = fixroom::init(…)`"]
#[derive(Debug)]
pub struct Guard {
    client: Client,
}

impl Guard {
    /// The client `init` made.
    pub fn client(&self) -> &Client {
        &self.client
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        {
            let mut global = GLOBAL
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if global
                .as_ref()
                .is_some_and(|current| std::sync::Arc::ptr_eq(&current.inner, &self.client.inner))
            {
                *global = None;
            }
        }
        self.client.close(EXIT_FLUSH);
    }
}

/// The global client, once [`init`] has run and until its guard is dropped.
pub fn client() -> Option<Client> {
    GLOBAL
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// A logger that logs through the global client. Fine before `init`.
pub fn logger() -> Logger {
    Logger::default()
}

/// A logger through the global client that adds these attributes to
/// everything it logs. Fine before `init`.
pub fn child(attributes: impl IntoAttributes) -> Logger {
    Logger::new(attributes)
}

/// Logs at `trace` through the global client.
pub fn trace(message: impl Into<String>, attributes: impl IntoAttributes) {
    logger().log(Level::Trace, message, attributes);
}

/// Logs at `debug` through the global client.
pub fn debug(message: impl Into<String>, attributes: impl IntoAttributes) {
    logger().log(Level::Debug, message, attributes);
}

/// Logs at `info` through the global client.
pub fn info(message: impl Into<String>, attributes: impl IntoAttributes) {
    logger().log(Level::Info, message, attributes);
}

/// Logs at `warn` through the global client.
pub fn warn(message: impl Into<String>, attributes: impl IntoAttributes) {
    logger().log(Level::Warn, message, attributes);
}

/// Logs at `error` through the global client. For an error value, use
/// [`capture_error`].
pub fn error(message: impl Into<String>, attributes: impl IntoAttributes) {
    logger().log(Level::Error, message, attributes);
}

/// Logs at `fatal` through the global client. It only logs.
pub fn fatal(message: impl Into<String>, attributes: impl IntoAttributes) {
    logger().log(Level::Fatal, message, attributes);
}

/// Logs at `level` through the global client.
pub fn log(level: Level, message: impl Into<String>, attributes: impl IntoAttributes) {
    logger().log(level, message, attributes);
}

/// Sends an error at `error` with its type, message, a backtrace of where it
/// was captured, and its `source()` chain. See [`Logger::capture_error`].
pub fn capture_error<E: std::error::Error + ?Sized + 'static>(
    error: &E,
    attributes: impl IntoAttributes,
) {
    logger().capture_error(error, attributes);
}

/// [`capture_error`] at another level.
pub fn capture_error_at<E: std::error::Error + ?Sized + 'static>(
    level: Level,
    error: &E,
    attributes: impl IntoAttributes,
) {
    logger().capture_error_at(level, error, attributes);
}

/// Who is using the app, on every record from now on; `None` after they sign
/// out. See [`Client::set_user`].
pub fn set_user(user: impl Into<Option<User>>) {
    if let Some(client) = client() {
        client.set_user(user);
    }
}

/// Adds attributes to every record from now on; a `null` value removes a key.
pub fn set_attributes(attributes: impl IntoAttributes) {
    if let Some(client) = client() {
        client.set_attributes(attributes);
    }
}

/// Sends a user's report as a ticket, after what is queued. Blocks until
/// Fixroom answers. See [`Client::feedback`].
pub fn feedback(feedback: Feedback) -> FeedbackResult {
    match client() {
        Some(client) => client.feedback(feedback),
        None => Err(FeedbackError {
            status: None,
            message: "The SDK is not initialized.".into(),
        }),
    }
}

/// Sends what is queued, waiting at most `timeout`. True when nothing is left.
pub fn flush(timeout: Duration) -> bool {
    client().is_none_or(|client| client.flush(timeout))
}

/// Sends what is queued (within `timeout`) and stops the global client, as
/// dropping the guard does.
pub fn close(timeout: Duration) -> bool {
    let client = GLOBAL
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    client.is_none_or(|client| client.close(timeout))
}

/// What the macros expand to. Not part of the API.
#[doc(hidden)]
pub mod __private {
    pub use crate::value::{debug, display, value};
    pub use serde_json::Map;

    use crate::{Attributes, Level, Logger};

    pub fn log(level: Level, message: impl Into<String>, attributes: Attributes) {
        crate::logger().log(level, message, attributes);
    }

    pub fn log_to(
        logger: &Logger,
        level: Level,
        message: impl Into<String>,
        attributes: Attributes,
    ) {
        logger.log(level, message, attributes);
    }
}
