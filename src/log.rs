//! `log` records as Fixroom records (feature `log`).
//!
//! ```ignore
//! let _guard = fixroom::init(fixroom::Options::new(key, "https://fixroom.example.com").service("api"));
//! fixroom::log::init(log::LevelFilter::Info).expect("no other logger was set");
//! log::warn!(ms = 1200; "slow query");
//! ```
//!
//! `log` takes one logger per process. To keep printing to the terminal
//! through another logger (env_logger, say), hand it to
//! [`FixroomLogger::forward_to`]: each record goes to both.
//!
//! Each record becomes a Fixroom record: its level, its message, its
//! key-values as attributes, the target as `log.logger`, and the file and
//! line as `code.filepath` and `code.lineno`.

use log::kv::{Error as KvError, Key, Value as KvValue, VisitSource};
use log::{LevelFilter, Log, Metadata, Record as LogRecord, SetLoggerError};
use serde_json::Value;

use crate::record::{Level, Record};
use crate::value::Attributes;
use crate::Logger;

/// Installs a [`FixroomLogger`] at `level` as the process's `log` logger.
pub fn init(level: LevelFilter) -> Result<(), SetLoggerError> {
    FixroomLogger::new(level).install()
}

/// A `log::Log` that sends records at or above its level to Fixroom, through
/// the global client (or the logger given to [`with_logger`](FixroomLogger::with_logger)),
/// and passes every record on to the logger given to
/// [`forward_to`](FixroomLogger::forward_to).
pub struct FixroomLogger {
    level: LevelFilter,
    logger: Logger,
    forward: Option<Box<dyn Log>>,
}

impl std::fmt::Debug for FixroomLogger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FixroomLogger")
            .field("level", &self.level)
            .field("forward", &self.forward.is_some())
            .finish()
    }
}

impl FixroomLogger {
    /// Sends records at `level` and above.
    pub fn new(level: LevelFilter) -> Self {
        FixroomLogger {
            level,
            logger: Logger::default(),
            forward: None,
        }
    }

    /// Sends through this logger (another client, or bound attributes).
    pub fn with_logger(mut self, logger: Logger) -> Self {
        self.logger = logger;
        self
    }

    /// Also passes every record to `logger`, which applies its own filter:
    /// `.forward_to(Box::new(env_logger::Builder::from_default_env().build()))`.
    pub fn forward_to(mut self, logger: Box<dyn Log>) -> Self {
        self.forward = Some(logger);
        self
    }

    /// Sets this as the process's `log` logger. With a logger to forward to,
    /// `log`'s maximum level is `Trace` and each logger filters for itself.
    pub fn install(self) -> Result<(), SetLoggerError> {
        let max = if self.forward.is_some() {
            LevelFilter::Trace
        } else {
            self.level
        };
        log::set_boxed_logger(Box::new(self))?;
        log::set_max_level(max);
        Ok(())
    }

    fn sends(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= self.level
    }
}

impl Log for FixroomLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.sends(metadata)
            || self
                .forward
                .as_ref()
                .is_some_and(|forward| forward.enabled(metadata))
    }

    fn log(&self, record: &LogRecord<'_>) {
        if let Some(forward) = &self.forward {
            if forward.enabled(record.metadata()) {
                forward.log(record);
            }
        }
        // Records from the SDK's own thread (ureq, rustls) are not sent.
        if !self.sends(record.metadata()) || crate::client::in_sdk() {
            return;
        }
        let mut attributes = Attributes::new();
        let mut visitor = KvVisitor(&mut attributes);
        let _ = record.key_values().visit(&mut visitor);
        attributes.insert("log.logger".into(), record.target().into());
        if let Some(file) = record.file() {
            attributes.insert("code.filepath".into(), file.into());
        }
        if let Some(line) = record.line() {
            attributes.insert("code.lineno".into(), line.into());
        }
        let level = match record.level() {
            log::Level::Error => Level::Error,
            log::Level::Warn => Level::Warn,
            log::Level::Info => Level::Info,
            log::Level::Debug => Level::Debug,
            log::Level::Trace => Level::Trace,
        };
        let mut output = Record::new(level, record.args().to_string());
        output.attributes = attributes;
        self.logger.emit(output);
    }

    fn flush(&self) {
        if let Some(forward) = &self.forward {
            forward.flush();
        }
        crate::flush(std::time::Duration::from_secs(2));
    }
}

struct KvVisitor<'a>(&'a mut Attributes);

impl<'kvs> VisitSource<'kvs> for KvVisitor<'_> {
    fn visit_pair(&mut self, key: Key<'kvs>, value: KvValue<'kvs>) -> Result<(), KvError> {
        let json = if let Some(number) = value.to_i64() {
            Value::from(number)
        } else if let Some(number) = value.to_u64() {
            Value::from(number)
        } else if let Some(number) = value.to_f64() {
            serde_json::Number::from_f64(number)
                .map(Value::Number)
                .unwrap_or_else(|| Value::String(number.to_string()))
        } else if let Some(flag) = value.to_bool() {
            Value::Bool(flag)
        } else {
            Value::String(value.to_string())
        };
        self.0.insert(key.as_str().to_owned(), json);
        Ok(())
    }
}
