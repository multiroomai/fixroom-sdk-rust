use std::fmt;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

use crate::value::Attributes;

/// How serious a record is. Ordered: `Trace < Debug < … < Fatal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Step-by-step detail.
    Trace,
    /// Detail for diagnosing a problem.
    Debug,
    /// Something normal happened.
    Info,
    /// Something unexpected that the app handled.
    Warn,
    /// Something failed.
    Error,
    /// Something failed and the app (or this part of it) cannot go on.
    Fatal,
}

impl Level {
    /// The name the API takes: `trace`, `debug`, `info`, `warn`, `error`, `fatal`.
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Trace => "trace",
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
            Level::Fatal => "fatal",
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The level name was not one of `trace`, `debug`, `info`, `warn` (or
/// `warning`), `error`, `fatal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseLevelError(String);

impl fmt::Display for ParseLevelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown level `{}`", self.0)
    }
}

impl std::error::Error for ParseLevelError {}

impl FromStr for Level {
    type Err = ParseLevelError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        match name.trim().to_ascii_lowercase().as_str() {
            "trace" => Ok(Level::Trace),
            "debug" => Ok(Level::Debug),
            "info" => Ok(Level::Info),
            "warn" | "warning" => Ok(Level::Warn),
            "error" => Ok(Level::Error),
            "fatal" | "critical" => Ok(Level::Fatal),
            _ => Err(ParseLevelError(name.to_owned())),
        }
    }
}

/// A captured error: its type, message and stack, as the API stores it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Exception {
    /// The error's type, e.g. `io::Error` or `BillingError`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The error's message (its `Display`).
    pub message: String,
    /// The backtrace, with each `source()` appended as `Caused by: …`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stacktrace: Option<String>,
}

/// One record, as the SDK sends it. `before_send` sees and may change it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Record {
    /// Milliseconds since the Unix epoch.
    pub timestamp: u64,
    /// How serious it is.
    pub level: Level,
    /// What happened.
    pub message: String,
    /// Everything else, merged from the user, `set_attributes`, the logger
    /// and the call, in that order of precedence (the call wins).
    #[serde(skip_serializing_if = "Attributes::is_empty")]
    pub attributes: Attributes,
    /// A name for the kind of record: `exception` for a captured error,
    /// `http.request` for a request log line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    /// The trace this record belongs to, as hex, when the app has one.
    #[serde(rename = "traceId", skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    /// The span this record belongs to, as hex, when the app has one.
    #[serde(rename = "spanId", skip_serializing_if = "Option::is_none")]
    pub span_id: Option<String>,
    /// The captured error, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exception: Option<Exception>,
}

impl Record {
    /// A record made now, with nothing but a level and a message.
    pub fn new(level: Level, message: impl Into<String>) -> Self {
        Record {
            timestamp: now_ms(),
            level,
            message: message.into(),
            attributes: Attributes::new(),
            event: None,
            trace_id: None,
            span_id: None,
            exception: None,
        }
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// Who is using the app, for [`set_user`](crate::set_user). Sent on every
/// record as `user.id`, `user.email`, `user.name` and `user.<key>`. Keep it
/// to what you need to find their errors: it is stored with the logs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct User {
    /// `user.id`.
    pub id: Option<String>,
    /// `user.email`.
    pub email: Option<String>,
    /// `user.name`.
    pub username: Option<String>,
    /// More, each sent as `user.<key>`.
    pub extra: Attributes,
}

impl User {
    /// A user with this id.
    pub fn new(id: impl ToString) -> Self {
        User {
            id: Some(id.to_string()),
            ..User::default()
        }
    }

    /// Sets `user.email`.
    pub fn email(mut self, email: impl Into<String>) -> Self {
        self.email = Some(email.into());
        self
    }

    /// Sets `user.name`.
    pub fn username(mut self, username: impl Into<String>) -> Self {
        self.username = Some(username.into());
        self
    }

    /// Adds `user.<key>`.
    pub fn extra(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.extra.insert(key.into(), value.into());
        self
    }

    pub(crate) fn attributes(&self) -> Attributes {
        let mut output = Attributes::new();
        for (key, value) in &self.extra {
            output.insert(format!("user.{key}"), value.clone());
        }
        let named = [
            ("user.id", &self.id),
            ("user.email", &self.email),
            ("user.name", &self.username),
        ];
        for (key, value) in named {
            if let Some(value) = value {
                output.insert(key.into(), Value::String(value.clone()));
            }
        }
        output
    }
}

/// What a user tells you from inside your app, for [`feedback`](crate::feedback).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Feedback {
    /// What they wrote. Required.
    pub message: String,
    /// A short title; Fixroom uses the first line of the message when left out.
    pub subject: Option<String>,
    /// Where to reach them; the user from `set_user` when left out.
    pub email: Option<String>,
    /// Their name; the user from `set_user` when left out.
    pub name: Option<String>,
}

impl Feedback {
    /// Feedback with this message.
    pub fn new(message: impl Into<String>) -> Self {
        Feedback {
            message: message.into(),
            ..Feedback::default()
        }
    }

    /// Sets the subject.
    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    /// Sets the email.
    pub fn email(mut self, email: impl Into<String>) -> Self {
        self.email = Some(email.into());
        self
    }

    /// Sets the name.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }
}

/// Why Fixroom did not take the feedback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackError {
    /// The HTTP status Fixroom answered, when it answered: 403 when the
    /// project does not accept feedback, 429 past the hourly cap.
    pub status: Option<u16>,
    /// What went wrong, in Fixroom's words when it said.
    pub message: String,
}

impl fmt::Display for FeedbackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FeedbackError {}

/// The ticket's id, or why there is none.
pub type FeedbackResult = Result<String, FeedbackError>;
