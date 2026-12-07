//! The client: a bounded queue, one background worker that sends batches,
//! dedupe of repeated errors, and feedback.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::logger::Logger;
use crate::options::{BeforeSend, Options};
use crate::record::{now_ms, Feedback, FeedbackError, FeedbackResult, Level, Record, User};
use crate::value::{normalize, normalize_map, Attributes, IntoAttributes};
use crate::{SDK_NAME, SDK_VERSION};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const FIRST_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// The API takes at most 1000 records and 1 MB per request.
const MAX_RECORDS_PER_REQUEST: usize = 1_000;
const MAX_BODY_BYTES: usize = 1_000_000;
/// Distinct errors tracked for dedupe; past it the oldest is reported and forgotten.
const MAX_REPEAT_KEYS: usize = 200;
/// The longest the worker sleeps without looking at its state again.
const MAX_SLEEP: Duration = Duration::from_secs(60);
const WORKER_NAME: &str = "fixroom-worker";

thread_local! {
    /// Set while this thread runs SDK code (the worker always, a caller while
    /// it is inside `before_send` or posting feedback). A record logged then
    /// came from the SDK itself, from `before_send`, or from the HTTP stack's
    /// own `log`/`tracing` calls, and is dropped: taking it would loop.
    static IN_SDK: Cell<bool> = const { Cell::new(false) };
}

/// Marks this thread as running SDK code until dropped.
pub(crate) struct SdkScope(bool);

impl SdkScope {
    pub(crate) fn enter() -> Self {
        SdkScope(IN_SDK.with(|flag| flag.replace(true)))
    }
}

impl Drop for SdkScope {
    fn drop(&mut self) {
        let previous = self.0;
        IN_SDK.with(|flag| flag.set(previous));
    }
}

pub(crate) fn in_sdk() -> bool {
    IN_SDK.with(Cell::get)
}

pub(crate) fn on_worker_thread() -> bool {
    thread::current().name() == Some(WORKER_NAME)
}

/// What the client has done so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// Records waiting to be sent.
    pub queued: usize,
    /// Records Fixroom accepted.
    pub sent: u64,
    /// Records dropped: the queue was full, or Fixroom answered that they were
    /// over the key's rate limit.
    pub dropped: u64,
    /// Records Fixroom refused (400, 401, 413).
    pub failed: u64,
    /// Errors held back by dedupe (sent as one record per window).
    pub repeated: u64,
}

/// Sends records to one Fixroom project. Cheap to clone: clones share the
/// queue and the worker. [`init`](crate::init) makes one and installs it as
/// the global client; make one yourself with [`Client::new`] to log to a
/// second project, and stop it with [`Client::close`].
#[derive(Clone)]
pub struct Client {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("enabled", &self.inner.enabled)
            .field("stats", &self.stats())
            .finish()
    }
}

pub(crate) struct Inner {
    enabled: bool,
    key: String,
    logs_url: String,
    feedback_url: String,
    pub(crate) capture_panics: bool,
    min_level: Level,
    flush_interval: Duration,
    max_batch_size: usize,
    max_queue_size: usize,
    dedupe_window: Option<Duration>,
    before_send: Option<BeforeSend>,
    debug: bool,
    resource: Attributes,
    agent: ureq::Agent,
    state: Mutex<State>,
    /// Wakes the worker.
    wake: Condvar,
    /// Wakes callers of `flush` when the worker finished a flush.
    idle: Condvar,
    worker: Mutex<Option<JoinHandle<()>>>,
    warned: Mutex<HashSet<String>>,
}

struct State {
    queue: VecDeque<Record>,
    /// When the oldest waiting record is due to be sent.
    deadline: Option<Instant>,
    backoff: Duration,
    retry_at: Option<Instant>,
    /// Flushes asked for and flushes done: a caller waits until `flushed`
    /// reaches the number it was given.
    flush_asked: u64,
    flushed: u64,
    /// Whether the last flush left nothing behind.
    flush_ok: bool,
    /// No more records are taken.
    stopped: bool,
    /// The worker exits once it has served the flushes asked for.
    shutdown: bool,
    user: Attributes,
    /// `attributes` from the options, then `set_attributes`.
    context: Attributes,
    repeats: HashMap<String, Repeat>,
    repeat_seq: u64,
    stats: Stats,
}

struct Repeat {
    until: Instant,
    count: u64,
    record: Record,
    seq: u64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic elsewhere must not stop logging, least of all the panic report.
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Client {
    /// A client for these options, with its worker started. A client that is
    /// disabled (`enabled: false`, or no key or host) takes every call and
    /// does nothing.
    pub fn new(options: Options) -> Client {
        let host = options.host.trim().trim_end_matches('/').to_owned();
        let key = options.key.trim().to_owned();
        let enabled = options.enabled && !key.is_empty() && !host.is_empty();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(REQUEST_TIMEOUT))
            .http_status_as_error(false)
            .user_agent(format!("{SDK_NAME}/{SDK_VERSION}"))
            .build()
            .into();
        let mut context = normalize_map(options.attributes.clone());
        context.retain(|_, value| !value.is_null());
        let inner = Arc::new(Inner {
            enabled,
            logs_url: format!("{host}/api/sdk/v1/logs"),
            feedback_url: format!("{host}/api/sdk/v1/feedback"),
            key,
            capture_panics: options.capture_panics,
            min_level: options.min_level,
            flush_interval: options.flush_interval.max(Duration::from_millis(1)),
            max_batch_size: options.max_batch_size.clamp(1, MAX_RECORDS_PER_REQUEST),
            max_queue_size: options.max_queue_size.max(1),
            dedupe_window: (options.dedupe && !options.dedupe_window.is_zero())
                .then_some(options.dedupe_window),
            before_send: options.before_send.clone(),
            debug: options.debug,
            resource: resource(&options),
            agent,
            state: Mutex::new(State {
                queue: VecDeque::new(),
                deadline: None,
                backoff: Duration::ZERO,
                retry_at: None,
                flush_asked: 0,
                flushed: 0,
                flush_ok: true,
                stopped: false,
                shutdown: false,
                user: Attributes::new(),
                context,
                repeats: HashMap::new(),
                repeat_seq: 0,
                stats: Stats::default(),
            }),
            wake: Condvar::new(),
            idle: Condvar::new(),
            worker: Mutex::new(None),
            warned: Mutex::new(HashSet::new()),
        });
        if options.enabled && !enabled {
            inner.warn_once(
                "config",
                "`key` and `host` are required; the SDK is disabled.",
            );
        }
        if enabled {
            let worker = Arc::clone(&inner);
            match thread::Builder::new()
                .name(WORKER_NAME.into())
                .spawn(move || worker.run())
            {
                Ok(handle) => *lock(&inner.worker) = Some(handle),
                Err(error) => inner.warn_once(
                    "thread",
                    &format!("could not start the worker thread ({error}); nothing will be sent."),
                ),
            }
        }
        Client { inner }
    }

    /// Whether this client sends anything.
    pub fn is_enabled(&self) -> bool {
        self.inner.enabled
    }

    /// What the client has done so far.
    pub fn stats(&self) -> Stats {
        let state = lock(&self.inner.state);
        Stats {
            queued: state.queue.len(),
            ..state.stats
        }
    }

    /// A logger that logs through this client.
    pub fn logger(&self) -> Logger {
        Logger::for_client(self.clone())
    }

    /// Who is using the app, on every record from now on (`user.id`,
    /// `user.email`, `user.name`, `user.<key>`); `None` after they sign out.
    pub fn set_user(&self, user: impl Into<Option<User>>) {
        let attributes = user
            .into()
            .map(|user| normalize_map(user.attributes()))
            .unwrap_or_default();
        lock(&self.inner.state).user = attributes;
    }

    /// Adds attributes to every record from now on. A `null` value removes
    /// that key.
    pub fn set_attributes(&self, attributes: impl IntoAttributes) {
        let mut state = lock(&self.inner.state);
        for (key, value) in attributes.into_attributes() {
            if value.is_null() {
                state.context.remove(&key);
            } else {
                state.context.insert(key, normalize(value));
            }
        }
    }

    /// Sends everything queued, waiting at most `timeout`. True when nothing
    /// is left: all of it was sent, or refused for good. Records Fixroom could
    /// not take now stay queued for a retry.
    pub fn flush(&self, timeout: Duration) -> bool {
        self.inner.flush(timeout)
    }

    /// Sends the repeats dedupe is holding and what is queued (within
    /// `timeout`), then stops: later records are ignored. True when nothing
    /// was left unsent. The [`Guard`](crate::Guard) does this when dropped.
    pub fn close(&self, timeout: Duration) -> bool {
        self.inner.close(timeout)
    }

    /// Sends what a user wrote as a ticket in the key's project, after what is
    /// queued, so the ticket finds the latest logs. It carries the resource
    /// and the user from `set_user`. Blocks until Fixroom answers (at most
    /// about 20 s); call it off the async executor. The project must accept
    /// in-app feedback (Tickets Room → In-app feedback). Never panics.
    pub fn feedback(&self, feedback: Feedback) -> FeedbackResult {
        self.inner.feedback(feedback)
    }

    /// Queues a record: merges the context, applies dedupe and `before_send`.
    /// False when it was not taken (disabled, stopped, below the level, or
    /// logged from inside the SDK).
    pub(crate) fn enqueue(&self, record: Record, bound: &Attributes) -> bool {
        self.inner.enqueue(record, bound)
    }

    /// Reports every repeat dedupe is holding now, instead of at the end of
    /// its window: for a panic or a shutdown.
    pub(crate) fn report_all_repeats(&self) {
        self.inner.report_repeats(None);
    }
}

fn resource(options: &Options) -> Attributes {
    let mut resource = Attributes::new();
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            resource.insert(key.into(), value);
        }
    };
    put("service.name", options.service.clone().map(Value::from));
    put(
        "deployment.environment",
        options.environment.clone().map(Value::from),
    );
    put("service.version", options.release.clone().map(Value::from));
    put("process.runtime.name", Some("rust".into()));
    // The compiler that built this crate, which is the one that built the app.
    put(
        "process.runtime.version",
        option_env!("FIXROOM_RUSTC_VERSION")
            .filter(|v| !v.is_empty())
            .map(Value::from),
    );
    put("process.pid", Some(std::process::id().into()));
    put("host.name", hostname().map(Value::from));
    resource.extend(normalize_map(options.resource.clone()));
    resource
}

/// The machine's name, from what the environment or the system says without
/// a system call: `HOSTNAME` (set in containers), `COMPUTERNAME` (Windows),
/// `/etc/hostname` or `/proc/sys/kernel/hostname` (Linux). Left out when none
/// says, e.g. on macOS outside a shell that exports it.
fn hostname() -> Option<String> {
    let from_env = ["HOSTNAME", "COMPUTERNAME"]
        .iter()
        .find_map(|name| std::env::var(name).ok());
    let from_file = || {
        ["/etc/hostname", "/proc/sys/kernel/hostname"]
            .iter()
            .find_map(|path| std::fs::read_to_string(path).ok())
    };
    from_env
        .or_else(from_file)
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
}

/// What makes two errors "the same" for dedupe: level, exception type,
/// message and the top stack frame.
fn fingerprint(record: &Record) -> String {
    let exception = record.exception.as_ref();
    let kind = exception.map(|e| e.kind.as_str()).unwrap_or("");
    let frame = exception
        .and_then(|e| e.stacktrace.as_deref())
        .map(crate::exception::top_frame)
        .unwrap_or("");
    format!(
        "{}\u{0}{kind}\u{0}{}\u{0}{frame}",
        record.level, record.message
    )
}

/// The JSON Fixroom answered, or `null` when it was not JSON.
fn read_answer(response: &mut ureq::http::Response<ureq::Body>) -> Value {
    response
        .body_mut()
        .read_to_string()
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null)
}

enum Outcome {
    Sent { accepted: u64, dropped: u64 },
    Retry(Option<Duration>),
    Refused,
}

#[derive(Serialize)]
struct SdkInfo {
    name: &'static str,
    version: &'static str,
}

const SDK_INFO: SdkInfo = SdkInfo {
    name: SDK_NAME,
    version: SDK_VERSION,
};

impl Inner {
    fn enqueue(&self, mut record: Record, bound: &Attributes) -> bool {
        if !self.enabled || in_sdk() || record.level < self.min_level {
            return false;
        }
        // Repeats whose window this record ends, sent before it.
        let mut ended = Vec::new();
        {
            let mut state = lock(&self.state);
            if state.stopped {
                return false;
            }
            // The record's own attributes win, then the logger's, then
            // set_attributes(), then the user.
            let mut attributes = state.user.clone();
            attributes.extend(state.context.iter().map(|(k, v)| (k.clone(), v.clone())));
            attributes.extend(bound.iter().map(|(k, v)| (k.clone(), v.clone())));
            attributes.append(&mut record.attributes);
            record.attributes = attributes;
            let repeat = self.is_repeat(&mut state, &record, &mut ended);
            drop(state);
            for record in ended.drain(..) {
                self.accept(record);
            }
            if repeat {
                return true;
            }
        }
        self.accept(record);
        true
    }

    /// Runs `before_send` (outside the lock: it is the app's code and may log)
    /// and queues what it returns.
    fn accept(&self, record: Record) {
        let record = match &self.before_send {
            None => Some(record),
            Some(hook) => {
                let _scope = SdkScope::enter();
                let fallback = record.clone();
                match catch_unwind(AssertUnwindSafe(|| hook(record))) {
                    Ok(result) => result,
                    Err(_) => {
                        self.debug_log("before_send panicked; the record is sent unchanged");
                        Some(fallback)
                    }
                }
            }
        };
        let Some(record) = record else { return };
        let mut state = lock(&self.state);
        if state.stopped {
            return;
        }
        let was_empty = state.queue.is_empty();
        state.queue.push_back(record);
        if state.queue.len() > self.max_queue_size {
            let excess = state.queue.len() - self.max_queue_size;
            state.queue.drain(..excess);
            state.stats.dropped += excess as u64;
            drop(state);
            self.warn_once(
                "queue",
                &format!(
                    "the queue is full ({}); the oldest records are being dropped.",
                    self.max_queue_size
                ),
            );
            return;
        }
        // The worker needs to hear of the first record (to set its deadline)
        // and of a full batch; waking it for every record would cost a context
        // switch per log line.
        if was_empty || state.queue.len() == self.max_batch_size {
            self.wake.notify_one();
        }
    }

    // ── dedupe ─────────────────────────────────────────────────────────

    /// True when the record repeats an error already sent in this window; it
    /// is counted instead. Repeats it ends (an expired window, or the oldest
    /// entry evicted) go to `ended`, to be queued once the lock is released.
    fn is_repeat(&self, state: &mut State, record: &Record, ended: &mut Vec<Record>) -> bool {
        let Some(window) = self.dedupe_window else {
            return false;
        };
        if record.level < Level::Error {
            return false;
        }
        let key = fingerprint(record);
        let now = Instant::now();
        if let Some(seen) = state.repeats.get_mut(&key) {
            if now < seen.until {
                seen.count += 1;
                state.stats.repeated += 1;
                // The worker sleeps until the window ends to report it.
                if seen.count == 1 {
                    self.wake.notify_one();
                }
                return true;
            }
        }
        if state.repeats.len() >= MAX_REPEAT_KEYS && !state.repeats.contains_key(&key) {
            if let Some(oldest) = state
                .repeats
                .iter()
                .min_by_key(|(_, repeat)| repeat.seq)
                .map(|(k, _)| k.clone())
            {
                let repeat = state.repeats.remove(&oldest);
                ended.extend(repeat.and_then(|repeat| self.repeat_record(repeat)));
            }
        }
        state.repeat_seq += 1;
        let seq = state.repeat_seq;
        // Whatever an expired entry counted goes out before the new window.
        if let Some(previous) = state.repeats.insert(
            key,
            Repeat {
                until: now + window,
                count: 0,
                record: record.clone(),
                seq,
            },
        ) {
            ended.extend(self.repeat_record(previous));
        }
        false
    }

    /// The one record standing for an error's repeats, if it had any.
    fn repeat_record(&self, repeat: Repeat) -> Option<Record> {
        if repeat.count == 0 {
            return None;
        }
        let mut record = repeat.record;
        record.timestamp = now_ms();
        record
            .attributes
            .insert("log.repeated".into(), repeat.count.into());
        let window = self.dedupe_window.unwrap_or_default().as_millis() as u64;
        record
            .attributes
            .insert("log.repeated_window_ms".into(), window.into());
        Some(record)
    }

    /// Reports the repeats whose window ended by `now`, or all of them when
    /// `now` is `None`. Records go through `before_send` like any other.
    fn report_repeats(&self, now: Option<Instant>) {
        let due: Vec<Repeat> = {
            let mut state = lock(&self.state);
            let keys: Vec<String> = state
                .repeats
                .iter()
                .filter(|(_, repeat)| now.is_none_or(|now| now >= repeat.until))
                .map(|(key, _)| key.clone())
                .collect();
            keys.iter()
                .filter_map(|key| state.repeats.remove(key))
                .collect()
        };
        for repeat in due {
            if let Some(record) = self.repeat_record(repeat) {
                self.accept(record);
            }
        }
    }

    // ── the worker ─────────────────────────────────────────────────────

    fn run(self: Arc<Self>) {
        // Everything this thread logs (ureq's and rustls's `log` calls
        // included) is the SDK's own and must not be sent.
        let _scope = SdkScope::enter();
        let mut state = lock(&self.state);
        loop {
            let now = Instant::now();
            if state
                .repeats
                .values()
                .any(|repeat| repeat.count > 0 && now >= repeat.until)
            {
                drop(state);
                self.report_repeats(Some(now));
                state = lock(&self.state);
                continue;
            }
            // Expired entries that counted nothing are forgotten.
            state
                .repeats
                .retain(|_, repeat| repeat.count > 0 || now < repeat.until);

            if state.queue.is_empty() {
                state.deadline = None;
            } else if state.deadline.is_none() {
                state.deadline = Some(now + self.flush_interval);
            }
            let flush_pending = state.flush_asked > state.flushed;
            if state.shutdown && !flush_pending {
                break;
            }
            let backing_off = state.retry_at.is_some_and(|at| now < at);
            let due = state.queue.len() >= self.max_batch_size
                || state.deadline.is_some_and(|at| now >= at);
            // A flush tries once even while backing off: it is someone
            // waiting (a shutdown, a panic, feedback), not the timer.
            if flush_pending || (!backing_off && due && !state.queue.is_empty()) {
                let serving = state.flush_asked;
                let (next, ok) = self.drain(state);
                state = next;
                if flush_pending {
                    state.flushed = serving;
                    state.flush_ok = ok;
                    self.idle.notify_all();
                }
                let after = Instant::now();
                state.deadline = if state.queue.is_empty() {
                    None
                } else {
                    Some(state.retry_at.map_or(after + self.flush_interval, |at| {
                        at.max(after + self.flush_interval)
                    }))
                };
                continue;
            }

            let mut wake_at = now + MAX_SLEEP;
            if let Some(deadline) = state.deadline {
                wake_at = wake_at.min(state.retry_at.map_or(deadline, |at| at.max(deadline)));
            }
            if let Some(until) = state
                .repeats
                .values()
                .filter(|repeat| repeat.count > 0)
                .map(|repeat| repeat.until)
                .min()
            {
                wake_at = wake_at.min(until);
            }
            let wait = wake_at
                .saturating_duration_since(now)
                .max(Duration::from_millis(1));
            state = self
                .wake
                .wait_timeout(state, wait)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
        drop(state);
        self.idle.notify_all();
    }

    /// Sends what is queued, a batch at a time, releasing the lock for each
    /// request. Stops at the first batch Fixroom cannot take now. Returns
    /// whether the queue was emptied.
    fn drain<'a>(&'a self, mut state: MutexGuard<'a, State>) -> (MutexGuard<'a, State>, bool) {
        loop {
            if state.queue.is_empty() {
                return (state, true);
            }
            let count = state.queue.len().min(self.max_batch_size);
            let batch: Vec<Record> = state.queue.drain(..count).collect();
            drop(state);

            let (body, sent, rest) = self.body(batch);
            let outcome = self.send(&body, sent.len());

            state = lock(&self.state);
            // What did not fit in this request goes back to the front, in order.
            for record in rest.into_iter().rev() {
                state.queue.push_front(record);
            }
            match outcome {
                Outcome::Sent { accepted, dropped } => {
                    state.stats.sent += accepted;
                    state.stats.dropped += dropped;
                    state.backoff = Duration::ZERO;
                    state.retry_at = None;
                }
                Outcome::Refused => {
                    state.stats.failed += sent.len() as u64;
                }
                Outcome::Retry(retry_after) => {
                    for record in sent.into_iter().rev() {
                        state.queue.push_front(record);
                    }
                    // Within the bound, the newest are the ones dropped here:
                    // the batch going back holds the oldest, still in order.
                    if state.queue.len() > self.max_queue_size {
                        let excess = state.queue.len() - self.max_queue_size;
                        let keep = self.max_queue_size;
                        state.queue.truncate(keep);
                        state.stats.dropped += excess as u64;
                    }
                    state.backoff = retry_after.unwrap_or_else(|| {
                        if state.backoff.is_zero() {
                            FIRST_BACKOFF
                        } else {
                            (state.backoff * 2).min(MAX_BACKOFF)
                        }
                    });
                    state.retry_at = Some(Instant::now() + state.backoff);
                    return (state, false);
                }
            }
        }
    }

    /// The request body for as many of `batch` as fit in 1 MB (at least one),
    /// the records it holds, and the rest.
    fn body(&self, batch: Vec<Record>) -> (Vec<u8>, Vec<Record>, Vec<Record>) {
        let mut head = br#"{"sdk":"#.to_vec();
        let _ = serde_json::to_writer(&mut head, &SDK_INFO);
        head.extend_from_slice(br#","resource":"#);
        let _ = serde_json::to_writer(&mut head, &self.resource);
        head.extend_from_slice(br#","logs":["#);
        let mut body = head;
        let mut sent = Vec::with_capacity(batch.len());
        let mut records = batch.into_iter();
        for record in records.by_ref() {
            let encoded = match serde_json::to_vec(&record) {
                Ok(encoded) => encoded,
                Err(error) => {
                    self.debug_log(&format!(
                        "a record could not be encoded and was dropped: {error}"
                    ));
                    continue;
                }
            };
            if !sent.is_empty() && body.len() + encoded.len() + 3 > MAX_BODY_BYTES {
                let mut rest = vec![record];
                rest.extend(records);
                body.extend_from_slice(b"]}");
                return (body, sent, rest);
            }
            if !sent.is_empty() {
                body.push(b',');
            }
            body.extend_from_slice(&encoded);
            sent.push(record);
        }
        body.extend_from_slice(b"]}");
        (body, sent, Vec::new())
    }

    fn send(&self, body: &[u8], count: usize) -> Outcome {
        if count == 0 {
            return Outcome::Sent {
                accepted: 0,
                dropped: 0,
            };
        }
        let response = self
            .agent
            .post(&self.logs_url)
            .header("Content-Type", "application/json")
            .header("Authorization", &format!("Bearer {}", self.key))
            .send(body);
        let mut response = match response {
            Ok(response) => response,
            Err(error) => {
                self.debug_log(&format!("Fixroom is unreachable; will retry: {error}"));
                return Outcome::Retry(None);
            }
        };
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<f64>().ok())
            .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
            .map(|seconds| Duration::from_secs_f64(seconds.min(3_600.0)));
        let answer: Value = read_answer(&mut response);
        if (200..300).contains(&status) {
            let accepted = answer
                .get("accepted")
                .and_then(Value::as_u64)
                .unwrap_or(count as u64);
            let dropped = answer.get("dropped").and_then(Value::as_u64).unwrap_or(0);
            self.debug_log(&format!(
                "sent {count} record(s): {accepted} accepted, {dropped} dropped"
            ));
            return Outcome::Sent { accepted, dropped };
        }
        if status == 429 || status >= 500 {
            self.debug_log(&format!("Fixroom answered {status}; will retry"));
            return Outcome::Retry(retry_after);
        }
        // 400, 401, 413: sending it again would get the same answer.
        let detail = answer
            .get("error")
            .and_then(Value::as_str)
            .map(|e| format!(": {e}"))
            .unwrap_or_default();
        self.warn_once(
            &format!("status-{status}"),
            &format!("Fixroom refused {count} record(s) ({status}){detail}"),
        );
        Outcome::Refused
    }

    fn flush(&self, timeout: Duration) -> bool {
        if !self.enabled {
            return true;
        }
        let deadline = Instant::now() + timeout;
        let mut state = lock(&self.state);
        if lock(&self.worker).is_none() || (state.shutdown && state.flush_asked == state.flushed) {
            return state.queue.is_empty();
        }
        state.flush_asked += 1;
        let target = state.flush_asked;
        self.wake.notify_one();
        while state.flushed < target {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            state = self
                .idle
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
        state.flush_ok
    }

    pub(crate) fn close(&self, timeout: Duration) -> bool {
        if !self.enabled || lock(&self.state).stopped {
            return true;
        }
        self.report_repeats(None);
        let ok = self.flush(timeout);
        {
            let mut state = lock(&self.state);
            state.stopped = true;
            state.shutdown = true;
        }
        self.wake.notify_one();
        let handle = lock(&self.worker).take();
        if let Some(handle) = handle {
            // An idle worker exits at once. One still waiting on Fixroom would
            // hold the caller (and process exit) up to the request timeout, so
            // it is left to finish on its own.
            if ok && !on_worker_thread() {
                let _ = handle.join();
            }
        }
        ok
    }

    fn feedback(&self, feedback: Feedback) -> FeedbackResult {
        let refuse = |message: &str| {
            Err(FeedbackError {
                status: None,
                message: message.to_owned(),
            })
        };
        if !self.enabled {
            return refuse("The SDK is disabled.");
        }
        let message = feedback.message.trim();
        if message.is_empty() {
            return refuse("Feedback needs a message.");
        }
        self.flush(REQUEST_TIMEOUT);

        #[derive(Serialize)]
        struct Body<'a> {
            sdk: SdkInfo,
            message: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            subject: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            email: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            name: Option<&'a str>,
            resource: &'a Attributes,
            user: &'a Attributes,
        }
        fn non_empty(value: &Option<String>) -> Option<&str> {
            value
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        }
        let user = lock(&self.state).user.clone();
        let body = Body {
            sdk: SDK_INFO,
            message,
            subject: non_empty(&feedback.subject),
            email: non_empty(&feedback.email),
            name: non_empty(&feedback.name),
            resource: &self.resource,
            user: &user,
        };
        let Ok(body) = serde_json::to_vec(&body) else {
            return refuse("The feedback could not be encoded.");
        };
        // The HTTP stack's own log lines on this thread are not records.
        let _scope = SdkScope::enter();
        let response = self
            .agent
            .post(&self.feedback_url)
            .header("Content-Type", "application/json")
            .header("Authorization", &format!("Bearer {}", self.key))
            .send(&body[..]);
        let mut response = match response {
            Ok(response) => response,
            Err(error) => {
                self.debug_log(&format!(
                    "Fixroom is unreachable; the feedback was not sent: {error}"
                ));
                return refuse("Fixroom is unreachable.");
            }
        };
        let status = response.status().as_u16();
        let answer: Value = read_answer(&mut response);
        if (200..300).contains(&status) {
            if let Some(id) = answer.get("id").and_then(Value::as_str) {
                return Ok(id.to_owned());
            }
        }
        let message = answer
            .get("error")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Err(FeedbackError {
            status: Some(status),
            message: message.unwrap_or_else(|| format!("Fixroom answered {status}.")),
        })
    }

    pub(crate) fn warn_once(&self, key: &str, message: &str) {
        if lock(&self.warned).insert(key.to_owned()) {
            // stderr, never `log` or `tracing`: those may lead back here.
            eprintln!("[fixroom] {message}");
        }
    }

    fn debug_log(&self, message: &str) {
        if self.debug {
            eprintln!("[fixroom] {message}");
        }
    }
}
