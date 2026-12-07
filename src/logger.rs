use std::error::Error;
use std::sync::Arc;

use crate::client::Client;
use crate::record::{Level, Record};
use crate::value::{normalize_map, Attributes, IntoAttributes};

/// Logs with a set of attributes attached. [`Logger::with`] makes one that
/// adds more.
///
/// A logger made from [`fixroom::logger()`](crate::logger) finds the global
/// client each time it logs, so one made before [`init`](crate::init) (in a
/// `static`, say) still logs once the app has started the SDK.
#[derive(Clone, Debug)]
pub struct Logger {
    client: Option<Client>,
    bound: Arc<Attributes>,
}

impl Default for Logger {
    fn default() -> Self {
        Logger::new(())
    }
}

impl Logger {
    /// A logger with these attributes that logs through the global client.
    pub fn new(attributes: impl IntoAttributes) -> Logger {
        Logger {
            client: None,
            bound: Arc::new(normalize_map(attributes.into_attributes())),
        }
    }

    pub(crate) fn for_client(client: Client) -> Logger {
        Logger {
            client: Some(client),
            bound: Arc::new(Attributes::new()),
        }
    }

    /// A logger that adds these attributes to everything it logs, e.g. a
    /// request id. Its attributes win over this logger's.
    pub fn with(&self, attributes: impl IntoAttributes) -> Logger {
        let mut bound = (*self.bound).clone();
        bound.extend(normalize_map(attributes.into_attributes()));
        Logger {
            client: self.client.clone(),
            bound: Arc::new(bound),
        }
    }

    /// The attributes this logger adds.
    pub fn attributes(&self) -> &Attributes {
        &self.bound
    }

    fn client(&self) -> Option<Client> {
        self.client.clone().or_else(crate::client)
    }

    /// Logs at `trace`.
    pub fn trace(&self, message: impl Into<String>, attributes: impl IntoAttributes) {
        self.log(Level::Trace, message, attributes);
    }

    /// Logs at `debug`.
    pub fn debug(&self, message: impl Into<String>, attributes: impl IntoAttributes) {
        self.log(Level::Debug, message, attributes);
    }

    /// Logs at `info`.
    pub fn info(&self, message: impl Into<String>, attributes: impl IntoAttributes) {
        self.log(Level::Info, message, attributes);
    }

    /// Logs at `warn`.
    pub fn warn(&self, message: impl Into<String>, attributes: impl IntoAttributes) {
        self.log(Level::Warn, message, attributes);
    }

    /// Logs at `error`. To send an error value with its stack, use
    /// [`capture_error`](Logger::capture_error).
    pub fn error(&self, message: impl Into<String>, attributes: impl IntoAttributes) {
        self.log(Level::Error, message, attributes);
    }

    /// Logs at `fatal`. It only logs; it does not stop anything.
    pub fn fatal(&self, message: impl Into<String>, attributes: impl IntoAttributes) {
        self.log(Level::Fatal, message, attributes);
    }

    /// Logs at `level`.
    pub fn log(&self, level: Level, message: impl Into<String>, attributes: impl IntoAttributes) {
        let mut record = Record::new(level, message);
        record.attributes = attributes.into_attributes();
        self.emit(record);
    }

    /// An error at `error`, like Sentry's `capture_error`: its type, its
    /// message, a backtrace of where it was captured, and each `source()` as
    /// a `Caused by:` line. Works with `dyn Error` too (`&*boxed`,
    /// `anyhow::Error` as `&*err`), taking the type from its `Debug`.
    pub fn capture_error<E: Error + ?Sized + 'static>(
        &self,
        error: &E,
        attributes: impl IntoAttributes,
    ) {
        self.capture_error_at(Level::Error, error, attributes);
    }

    /// [`capture_error`](Logger::capture_error) at another level.
    pub fn capture_error_at<E: Error + ?Sized + 'static>(
        &self,
        level: Level,
        error: &E,
        attributes: impl IntoAttributes,
    ) {
        let Some(client) = self.client() else { return };
        // The backtrace is costly; skip it when the record would be dropped.
        if !client.is_enabled() || crate::client::in_sdk() {
            return;
        }
        let exception = crate::exception::describe(error);
        let mut record = Record::new(level, format!("{}: {}", exception.kind, exception.message));
        record.attributes = attributes.into_attributes();
        record.event = Some("exception".into());
        record.exception = Some(exception);
        self.emit_to(&client, record);
    }

    /// Sends a record built elsewhere (by a logger adapter, say) with its own
    /// time, event, trace context or exception. The logger's attributes are
    /// added; the record's own win.
    pub fn emit(&self, record: Record) {
        if let Some(client) = self.client() {
            self.emit_to(&client, record);
        }
    }

    fn emit_to(&self, client: &Client, mut record: Record) {
        record.attributes = normalize_map(std::mem::take(&mut record.attributes));
        client.enqueue(record, &self.bound);
    }
}
