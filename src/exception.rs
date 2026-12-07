//! Errors and panics as the API's `exception`: type, message, and a stack
//! with the `source()` chain appended as `Caused by: …` lines.

use std::backtrace::Backtrace;
use std::error::Error;
use std::fmt::Write as _;

use crate::record::Exception;

/// Causes followed at most; a chain longer than this is a loop or a mistake.
const MAX_CAUSES: usize = 10;

/// Leading frames that are the backtrace machinery, the panic machinery or
/// this SDK, not the code that failed. Dropping them makes the first frame
/// the caller's, which is also what dedupe compares.
const MACHINERY: &[&str] = &[
    "std::backtrace",
    "std::backtrace_rs",
    "backtrace::",
    "std::sys::backtrace",
    "std::sys_common::backtrace",
    "std::panicking",
    "std::panic::",
    "core::panicking",
    "core::ops::function",
    "rust_begin_unwind",
    "__rustc",
    "fixroom::",
    "<fixroom::",
    "<alloc::boxed::Box<F,A> as core::ops::function::Fn",
    "<alloc::boxed::Box<F> as core::ops::function::Fn",
];

/// An error with a backtrace of where it was captured.
pub(crate) fn describe<E: Error + ?Sized + 'static>(error: &E) -> Exception {
    let kind = type_of(error);
    let message = error.to_string();
    let mut stacktrace = format!("{kind}: {message}");
    let frames = backtrace_frames(&Backtrace::force_capture().to_string());
    if !frames.is_empty() {
        stacktrace.push('\n');
        stacktrace.push_str(&frames);
    }
    append_causes(&mut stacktrace, error.source());
    Exception {
        kind,
        message,
        stacktrace: Some(stacktrace),
    }
}

/// An error seen through `dyn Error` (a `tracing` field), with the place it
/// was logged instead of a backtrace: capturing one for every logged error
/// would be costly, and the event already says where it came from.
#[cfg(feature = "tracing")]
pub(crate) fn describe_dyn(error: &(dyn Error + 'static), at: Option<String>) -> Exception {
    let kind = from_debug(error);
    let message = error.to_string();
    let mut stacktrace = format!("{kind}: {message}");
    if let Some(at) = at {
        let _ = write!(stacktrace, "\n    at {at}");
    }
    append_causes(&mut stacktrace, error.source());
    Exception {
        kind,
        message,
        stacktrace: Some(stacktrace),
    }
}

fn append_causes(stacktrace: &mut String, mut cause: Option<&(dyn Error + 'static)>) {
    let mut depth = 0;
    while let Some(error) = cause {
        if depth == MAX_CAUSES {
            break;
        }
        let _ = write!(stacktrace, "\nCaused by: {error}");
        cause = error.source();
        depth += 1;
    }
}

/// The error's type: the concrete type when the caller had one, otherwise
/// (`dyn Error`, `Box<dyn Error>`, anyhow's `&*err`) the name its `Debug`
/// starts with, which for a derived `Debug` is the type or variant name.
fn type_of<E: Error + ?Sized + 'static>(error: &E) -> String {
    let name = std::any::type_name::<E>();
    if name.starts_with("dyn ") || name.contains("<dyn ") {
        return from_debug(error);
    }
    short_type_name(name)
}

fn from_debug<E: Error + ?Sized>(error: &E) -> String {
    let debug = format!("{error:?}");
    let ident: String = debug
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    // A derived Debug is `Name`, `Name(…)` or `Name { … }`. Anything else
    // (anyhow's Debug is the message, "Failed to …") is not a type name.
    let rest = &debug[ident.len()..];
    let derived = rest.is_empty() || rest.starts_with('(') || rest.starts_with(" {");
    if derived && ident.chars().next().is_some_and(char::is_uppercase) {
        ident
    } else {
        "Error".to_owned()
    }
}

/// `std::io::error::Error` → `io::Error`, `myapp::billing::BillingError` →
/// `BillingError`, `serde_json::error::Error` → `serde_json::Error`: the
/// type's own name, and its crate or module when the name alone (`Error`)
/// says nothing. Generic arguments are shortened the same way.
pub(crate) fn short_type_name(full: &str) -> String {
    let mut output = String::with_capacity(full.len());
    let mut path = String::new();
    for c in full.chars() {
        if c.is_alphanumeric() || c == '_' || c == ':' {
            path.push(c);
        } else {
            output.push_str(&short_path(&path));
            path.clear();
            output.push(c);
        }
    }
    output.push_str(&short_path(&path));
    output
}

fn short_path(path: &str) -> String {
    let segments: Vec<&str> = path
        .split("::")
        .filter(|segment| !segment.is_empty())
        .collect();
    let Some((last, parents)) = segments.split_last() else {
        return path.to_owned();
    };
    if *last != "Error" {
        return (*last).to_owned();
    }
    // A module named after the type (`error::Error`) and the standard
    // library's crate names say nothing; the nearest other parent does.
    let parent = parents.iter().rev().find(|segment| {
        !segment.eq_ignore_ascii_case(last) && !matches!(**segment, "std" | "core" | "alloc")
    });
    match parent {
        Some(parent) => format!("{parent}::{last}"),
        None => (*last).to_owned(),
    }
}

/// A backtrace's `Display`, without the frames of the backtrace and panic
/// machinery at the top, and without the runtime's start-up frames at the
/// bottom (what Rust's short backtraces leave out), numbered from 0.
pub(crate) fn backtrace_frames(rendered: &str) -> String {
    let mut frames: Vec<Vec<&str>> = Vec::new();
    for line in rendered.lines() {
        if frame_symbol(line).is_some() {
            frames.push(vec![line]);
        } else if let Some(frame) = frames.last_mut() {
            frame.push(line);
        }
    }
    let start = frames
        .iter()
        .position(|frame| {
            let symbol = frame_symbol(frame[0]).unwrap_or_default();
            !MACHINERY.iter().any(|prefix| symbol.starts_with(prefix))
        })
        .unwrap_or(frames.len());
    let mut output = String::new();
    for (number, frame) in frames[start..].iter().enumerate() {
        let symbol = frame_symbol(frame[0]).unwrap_or_default();
        if symbol.contains("__rust_begin_short_backtrace") {
            break;
        }
        if !output.is_empty() {
            output.push('\n');
        }
        let _ = write!(output, "{number:>4}: {symbol}");
        for line in &frame[1..] {
            output.push('\n');
            output.push_str(line);
        }
    }
    output
}

/// The symbol of a frame's first line (`   12: myapp::main`), or `None` for
/// any other line.
fn frame_symbol(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let (number, rest) = trimmed.split_once(": ")?;
    (!number.is_empty() && number.chars().all(|c| c.is_ascii_digit())).then_some(rest.trim())
}

/// The first frame of a stack, for dedupe: the first `at file:line` line,
/// else the first frame's symbol.
pub(crate) fn top_frame(stacktrace: &str) -> &str {
    let mut first_symbol = None;
    for line in stacktrace.lines().skip(1) {
        let trimmed = line.trim();
        if trimmed.starts_with("at ") {
            return trimmed;
        }
        if first_symbol.is_none() {
            first_symbol = frame_symbol(line);
        }
    }
    first_symbol.unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_type_names() {
        assert_eq!(short_type_name("std::io::error::Error"), "io::Error");
        assert_eq!(
            short_type_name("serde_json::error::Error"),
            "serde_json::Error"
        );
        assert_eq!(
            short_type_name("myapp::billing::BillingError"),
            "BillingError"
        );
        assert_eq!(
            short_type_name("core::num::error::ParseIntError"),
            "ParseIntError"
        );
        assert_eq!(
            short_type_name("myapp::Wrapper<std::io::error::Error>"),
            "Wrapper<io::Error>"
        );
        assert_eq!(short_type_name("core::error::Error"), "Error");
    }

    #[test]
    fn trims_machinery_frames() {
        let rendered = "   0: std::backtrace_rs::backtrace::trace\n             at /rustc/x/backtrace.rs:1:1\n   1: std::backtrace::Backtrace::force_capture\n   2: fixroom::exception::describe\n   3: myapp::charge\n             at ./src/main.rs:10:5\n   4: myapp::main\n   5: std::sys::backtrace::__rust_begin_short_backtrace\n   6: main";
        let frames = backtrace_frames(rendered);
        assert_eq!(
            frames,
            "   0: myapp::charge\n             at ./src/main.rs:10:5\n   1: myapp::main"
        );
        assert_eq!(
            top_frame(&format!("E: m\n{frames}")),
            "at ./src/main.rs:10:5"
        );
    }

    #[test]
    fn follows_the_source_chain() {
        #[derive(Debug)]
        struct Outer(std::io::Error);
        impl std::fmt::Display for Outer {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("could not charge")
            }
        }
        impl Error for Outer {
            fn source(&self) -> Option<&(dyn Error + 'static)> {
                Some(&self.0)
            }
        }
        let error = Outer(std::io::Error::other("connection reset"));
        let exception = describe(&error);
        assert_eq!(exception.kind, "Outer");
        assert_eq!(exception.message, "could not charge");
        let stack = exception.stacktrace.unwrap();
        assert!(stack.starts_with("Outer: could not charge"));
        assert!(stack.ends_with("\nCaused by: connection reset"));

        let boxed: Box<dyn Error> = Box::new(Outer(std::io::Error::other("x")));
        assert_eq!(describe(&*boxed).kind, "Outer");
        let sendable: Box<dyn Error + Send + Sync> = "Failed to connect".into();
        assert_eq!(describe(&*sendable).kind, "Error");
    }
}
