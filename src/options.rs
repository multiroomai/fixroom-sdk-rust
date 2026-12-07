use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use crate::record::{Level, Record};
use crate::value::{Attributes, IntoAttributes};

/// Changes or drops a record before it leaves the app, e.g. to redact.
/// Returning `None` drops it.
pub type BeforeSend = Arc<dyn Fn(Record) -> Option<Record> + Send + Sync>;

/// How the SDK is set up. Fill in the fields with `..Default::default()`, or
/// chain the builder methods from [`Options::new`]:
///
/// ```no_run
/// let options = fixroom::Options::new("fxk_…", "https://fixroom.example.com")
///     .service("checkout-api")
///     .release(env!("CARGO_PKG_VERSION"));
/// ```
#[derive(Clone)]
pub struct Options {
    /// The project's SDK key (`fxk_…`), from the project's Logs Monitoring tab.
    pub key: String,
    /// Where Fixroom is, e.g. `https://fixroom.example.com`.
    pub host: String,
    /// `service.name`, what logs are grouped by. Fixroom uses the key's name when left out.
    pub service: Option<String>,
    /// `deployment.environment`. Fixroom uses the key's environment when left out.
    pub environment: Option<String>,
    /// `service.version`: your app's version or commit.
    pub release: Option<String>,
    /// More resource attributes, sent once per batch.
    pub resource: Attributes,
    /// Attributes on every record.
    pub attributes: Attributes,
    /// Records below this level are not sent. Default [`Level::Debug`].
    pub min_level: Level,
    /// Report panics as `fatal` records, then run the panic hook that was
    /// there before. Default `true`.
    pub capture_panics: bool,
    /// How long a record may wait before its batch is sent. Default 2 s.
    pub flush_interval: Duration,
    /// A batch is sent at once when it reaches this size. Default 50, at most 1000.
    pub max_batch_size: usize,
    /// Records held while Fixroom is unreachable; past it the oldest are
    /// dropped and counted. Default 1000.
    pub max_queue_size: usize,
    /// The same `error` or `fatal` record (level, exception type, message and
    /// top stack frame) is sent once per window; repeats are counted and sent
    /// as one record with `log.repeated` when the window ends. Default `true`.
    pub dedupe: bool,
    /// The dedupe window. Default 60 s.
    pub dedupe_window: Duration,
    /// Change or drop a record before it is queued.
    pub before_send: Option<BeforeSend>,
    /// `false` makes every call a no-op, e.g. in tests. Default `true`.
    pub enabled: bool,
    /// Print what the SDK is doing to stderr. Default `false`.
    pub debug: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            key: String::new(),
            host: String::new(),
            service: None,
            environment: None,
            release: None,
            resource: Attributes::new(),
            attributes: Attributes::new(),
            min_level: Level::Debug,
            capture_panics: true,
            flush_interval: Duration::from_secs(2),
            max_batch_size: 50,
            max_queue_size: 1_000,
            dedupe: true,
            dedupe_window: Duration::from_secs(60),
            before_send: None,
            enabled: true,
            debug: false,
        }
    }
}

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Options")
            // The key is a credential; only its start is shown.
            .field(
                "key",
                &format_args!("{}…", self.key.chars().take(8).collect::<String>()),
            )
            .field("host", &self.host)
            .field("service", &self.service)
            .field("environment", &self.environment)
            .field("release", &self.release)
            .field("resource", &self.resource)
            .field("attributes", &self.attributes)
            .field("min_level", &self.min_level)
            .field("capture_panics", &self.capture_panics)
            .field("flush_interval", &self.flush_interval)
            .field("max_batch_size", &self.max_batch_size)
            .field("max_queue_size", &self.max_queue_size)
            .field("dedupe", &self.dedupe)
            .field("dedupe_window", &self.dedupe_window)
            .field("before_send", &self.before_send.as_ref().map(|_| "Fn"))
            .field("enabled", &self.enabled)
            .field("debug", &self.debug)
            .finish()
    }
}

impl Options {
    /// Options with a key and a host, everything else default.
    pub fn new(key: impl Into<String>, host: impl Into<String>) -> Self {
        Options {
            key: key.into(),
            host: host.into(),
            ..Options::default()
        }
    }

    /// Sets `service.name`.
    pub fn service(mut self, service: impl Into<String>) -> Self {
        self.service = Some(service.into());
        self
    }

    /// Sets `deployment.environment`.
    pub fn environment(mut self, environment: impl Into<String>) -> Self {
        self.environment = Some(environment.into());
        self
    }

    /// Sets `service.version`.
    pub fn release(mut self, release: impl Into<String>) -> Self {
        self.release = Some(release.into());
        self
    }

    /// Adds resource attributes.
    pub fn resource(mut self, resource: impl IntoAttributes) -> Self {
        self.resource.extend(resource.into_attributes());
        self
    }

    /// Adds attributes on every record.
    pub fn attributes(mut self, attributes: impl IntoAttributes) -> Self {
        self.attributes.extend(attributes.into_attributes());
        self
    }

    /// Sets the lowest level sent.
    pub fn min_level(mut self, level: Level) -> Self {
        self.min_level = level;
        self
    }

    /// Turns panic capture on or off.
    pub fn capture_panics(mut self, capture: bool) -> Self {
        self.capture_panics = capture;
        self
    }

    /// Sets how long a record may wait before its batch is sent.
    pub fn flush_interval(mut self, interval: Duration) -> Self {
        self.flush_interval = interval;
        self
    }

    /// Sets the batch size.
    pub fn max_batch_size(mut self, size: usize) -> Self {
        self.max_batch_size = size;
        self
    }

    /// Sets how many records are held at most.
    pub fn max_queue_size(mut self, size: usize) -> Self {
        self.max_queue_size = size;
        self
    }

    /// Turns dedupe on or off.
    pub fn dedupe(mut self, dedupe: bool) -> Self {
        self.dedupe = dedupe;
        self
    }

    /// Sets the dedupe window.
    pub fn dedupe_window(mut self, window: Duration) -> Self {
        self.dedupe_window = window;
        self
    }

    /// Sets the hook that changes or drops records.
    pub fn before_send(
        mut self,
        hook: impl Fn(Record) -> Option<Record> + Send + Sync + 'static,
    ) -> Self {
        self.before_send = Some(Arc::new(hook));
        self
    }

    /// Turns the SDK on or off.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Turns the SDK's own messages on stderr on or off.
    pub fn debug(mut self, debug: bool) -> Self {
        self.debug = debug;
        self
    }
}
