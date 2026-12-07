//! Panics as `fatal` records.

use std::backtrace::Backtrace;
use std::panic::{self, PanicHookInfo};
use std::sync::Once;
use std::time::Duration;

use crate::client::{in_sdk, on_worker_thread};
use crate::record::{Exception, Level, Record};
use crate::value::truncate;

/// How long a panic waits for its report to be sent.
const PANIC_FLUSH: Duration = Duration::from_secs(2);

static INSTALL: Once = Once::new();

/// Installs the hook once per process. It looks the global client up when a
/// panic happens, so `init` called again (or a client closed) needs no new
/// hook, and a disabled or panic-blind client reports nothing.
pub(crate) fn install() {
    INSTALL.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            report(info);
            previous(info);
        }));
    });
}

fn report(info: &PanicHookInfo<'_>) {
    // A panic inside the SDK (or in `before_send`) is not reported: that
    // could panic again. A panic on the worker would wait for itself.
    if in_sdk() || on_worker_thread() {
        return;
    }
    let Some(client) = crate::client() else {
        return;
    };
    if !client.is_enabled() || !client.inner.capture_panics {
        return;
    }
    let message = payload_message(info);
    let mut stacktrace = format!("panic: {message}");
    let frames = crate::exception::backtrace_frames(&Backtrace::force_capture().to_string());
    if !frames.is_empty() {
        stacktrace.push('\n');
        stacktrace.push_str(&frames);
    }
    let mut record = Record::new(Level::Fatal, format!("panic: {message}"));
    record.event = Some("exception".into());
    record
        .attributes
        .insert("error.source".into(), "panic".into());
    if let Some(name) = std::thread::current().name() {
        record.attributes.insert("thread.name".into(), name.into());
    }
    if let Some(location) = info.location() {
        record
            .attributes
            .insert("code.filepath".into(), location.file().into());
        record
            .attributes
            .insert("code.lineno".into(), location.line().into());
        record
            .attributes
            .insert("code.column".into(), location.column().into());
    }
    record.exception = Some(Exception {
        kind: "panic".into(),
        message: truncate(message),
        stacktrace: Some(stacktrace),
    });
    client.logger().emit(record);
    // The process may be about to end (the main thread, `panic = "abort"`):
    // send now what dedupe holds and what is queued.
    client.report_all_repeats();
    client.flush(PANIC_FLUSH);
}

fn payload_message(info: &PanicHookInfo<'_>) -> String {
    let payload = info.payload();
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "Box<dyn Any>".to_owned()
    }
}
