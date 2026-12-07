//! `tracing` events as Fixroom records (feature `tracing`).
//!
//! ```ignore
//! use tracing_subscriber::prelude::*;
//!
//! let _guard = fixroom::init(fixroom::Options::new(key, "https://fixroom.example.com").service("api"));
//! tracing_subscriber::registry()
//!     .with(tracing_subscriber::fmt::layer())
//!     .with(fixroom::tracing::layer())
//!     .init();
//!
//! tracing::info!(order_id = 42, "checkout done");
//! ```
//!
//! Each event becomes a record: its level (`TRACE` → `trace` … `ERROR` →
//! `error`), its `message` as the message, its other fields as attributes,
//! the fields of the spans it is in (inner spans win, the event's own fields
//! win over both), the target as `log.logger`, and the file and line as
//! `code.filepath` and `code.lineno`. An error recorded as a field
//! (`error = &err as &dyn std::error::Error`) becomes the record's exception,
//! with its `source()` chain.
//!
//! Filter what reaches Fixroom with the subscriber's own filters, e.g.
//! `fixroom::tracing::layer().with_filter(LevelFilter::INFO)`, or with
//! `min_level` in the options.

use std::fmt;

use serde_json::Value;
use tracing_core::field::{Field, Visit};
use tracing_core::span::{Attributes as SpanAttributes, Id, Record as SpanRecord};
use tracing_core::{Event, Level as TracingLevel, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

use crate::record::{Exception, Level, Record};
use crate::value::Attributes;
use crate::{Client, Logger};

/// A layer that sends events through the global client.
pub fn layer() -> FixroomLayer {
    FixroomLayer {
        logger: Logger::default(),
    }
}

/// The layer [`layer()`] makes. Add it to a `tracing_subscriber` registry.
#[derive(Clone, Debug)]
pub struct FixroomLayer {
    logger: Logger,
}

impl FixroomLayer {
    /// Sends through this client instead of the global one.
    pub fn with_client(client: &Client) -> FixroomLayer {
        FixroomLayer {
            logger: client.logger(),
        }
    }

    /// Sends through this logger, adding its attributes to every event.
    pub fn with_logger(logger: Logger) -> FixroomLayer {
        FixroomLayer { logger }
    }
}

/// A span's fields, kept in its extensions until it closes.
struct SpanFields(Attributes);

impl<S> Layer<S> for FixroomLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &SpanAttributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else { return };
        let mut visitor = FieldVisitor::default();
        attrs.record(&mut visitor);
        span.extensions_mut().insert(SpanFields(visitor.fields));
    }

    fn on_record(&self, id: &Id, values: &SpanRecord<'_>, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else { return };
        let mut visitor = FieldVisitor::default();
        values.record(&mut visitor);
        let mut extensions = span.extensions_mut();
        match extensions.get_mut::<SpanFields>() {
            Some(fields) => fields.0.extend(visitor.fields),
            None => extensions.insert(SpanFields(visitor.fields)),
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        // The SDK's own thread (the HTTP stack logging through tracing-log)
        // must not feed itself.
        if crate::client::in_sdk() {
            return;
        }
        let metadata = event.metadata();
        let mut attributes = Attributes::new();
        if let Some(scope) = ctx.event_scope(event) {
            for span in scope.from_root() {
                if let Some(fields) = span.extensions().get::<SpanFields>() {
                    attributes.extend(fields.0.iter().map(|(k, v)| (k.clone(), v.clone())));
                }
            }
        }
        let at = metadata
            .file()
            .map(|file| format!("{file}:{}", metadata.line().unwrap_or(0)));
        let mut visitor = FieldVisitor {
            at,
            ..FieldVisitor::default()
        };
        event.record(&mut visitor);

        let mut logger_name = metadata.target().to_owned();
        let mut file = metadata.file().map(str::to_owned);
        let mut line = metadata.line();
        // Events bridged from the `log` crate by tracing-log carry where they
        // came from as fields.
        if let Some(Value::String(target)) = visitor.fields.remove("log.target") {
            logger_name = target;
        }
        if let Some(Value::String(path)) = visitor.fields.remove("log.file") {
            file = Some(path);
        }
        if let Some(number) = visitor.fields.remove("log.line").and_then(|v| v.as_u64()) {
            line = u32::try_from(number).ok();
        }
        visitor.fields.remove("log.module_path");
        attributes.extend(visitor.fields);
        attributes.insert("log.logger".into(), logger_name.into());
        if let Some(file) = &file {
            attributes.insert("code.filepath".into(), file.clone().into());
        }
        if let Some(line) = line {
            attributes.insert("code.lineno".into(), line.into());
        }

        let level = level(metadata.level());
        let exception = visitor.error;
        let message = match (visitor.message, &exception) {
            (Some(message), _) => message,
            (None, Some(exception)) => format!("{}: {}", exception.kind, exception.message),
            (None, None) => metadata.name().to_owned(),
        };
        let mut record = Record::new(level, message);
        record.attributes = attributes;
        record.exception = exception;
        self.logger.emit(record);
    }
}

fn level(level: &TracingLevel) -> Level {
    match *level {
        TracingLevel::TRACE => Level::Trace,
        TracingLevel::DEBUG => Level::Debug,
        TracingLevel::INFO => Level::Info,
        TracingLevel::WARN => Level::Warn,
        _ => Level::Error,
    }
}

#[derive(Default)]
struct FieldVisitor {
    message: Option<String>,
    error: Option<Exception>,
    fields: Attributes,
    at: Option<String>,
}

impl FieldVisitor {
    fn put(&mut self, field: &Field, value: Value) {
        if field.name() == "message" {
            self.message = Some(match value {
                Value::String(text) => text,
                other => other.to_string(),
            });
        } else {
            self.fields.insert(field.name().to_owned(), value);
        }
    }
}

impl Visit for FieldVisitor {
    fn record_f64(&mut self, field: &Field, value: f64) {
        let value = serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(value.to_string()));
        self.put(field, value);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.put(field, value.into());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.put(field, value.into());
    }

    fn record_i128(&mut self, field: &Field, value: i128) {
        // JSON numbers past 64 bits lose precision in most readers.
        let value = i64::try_from(value)
            .map(Value::from)
            .unwrap_or_else(|_| Value::String(value.to_string()));
        self.put(field, value);
    }

    fn record_u128(&mut self, field: &Field, value: u128) {
        let value = u64::try_from(value)
            .map(Value::from)
            .unwrap_or_else(|_| Value::String(value.to_string()));
        self.put(field, value);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.put(field, value.into());
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field, value.into());
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        if self.error.is_none() {
            self.error = Some(crate::exception::describe_dyn(value, self.at.clone()));
        }
        self.put(field, Value::String(value.to_string()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.put(field, Value::String(format!("{value:?}")));
    }
}
