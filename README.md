# fixroom

Send logs, errors and panics from Rust apps to a Fixroom project, the way you
would with Sentry. No OpenTelemetry; three small dependencies (ureq with
rustls, serde, serde_json).

```rust
let _guard = fixroom::init(
    fixroom::Options::new(std::env::var("FIXROOM_KEY").unwrap_or_default(), "https://fixroom.example.com")
        .service("checkout-api")
        .release(env!("CARGO_PKG_VERSION")),
);

fixroom::info!("order placed", order_id = 42, "payment.provider" => "stripe");

if let Err(err) = charge(&order) {
    fixroom::capture_error(&err, [("order.id", order.id.as_str())]); // type, message, backtrace, source() chain
}

let log = fixroom::child([("module", "billing")]); // bound attributes; fine before init()
log.warn("slow query", [("ms", 1200)]);

fixroom::set_user(fixroom::User::new(user.id).email(&user.email)); // on every record from now on; None on sign-out
fixroom::set_attributes([("tenant", "acme")]);                    // likewise; a null value removes one
```

Keep the guard for as long as the app runs (`let _guard` at the top of
`main`; `let _ =` would drop it at once). Dropping it sends what is queued,
within 2 s, and stops the worker thread. A process stopped by a signal runs
no destructors: on SIGTERM, return from `main` (for example after
`tokio::signal::ctrl_c().await`) or call `fixroom::flush(Duration::from_secs(2))`
before exiting. `std::process::exit` skips destructors too.

## What it does

- Batches records (50, or every 2 s) on one background thread and posts plain
  JSON to `<host>/api/sdk/v1/logs`. Logging never blocks on the network and
  never panics into your app.
- Retries with exponential backoff (1 s doubling to 60 s, or `Retry-After`)
  while Fixroom is unreachable or answers 429/5xx, and holds at most
  `max_queue_size` records (default 1000), dropping the oldest and counting
  them. A 400/401/413 is not retried; the SDK says so once on stderr.
- Reports panics as `fatal` records with the message, file, line, thread and
  backtrace (`capture_panics`, default on), sends them within 2 s, then runs
  the panic hook that was there before, so the panic prints and unwinds (or
  aborts) as it would have.
- Sends the same error once a minute (`dedupe`). Repeats are counted and sent
  as one record with `log.repeated` when the minute ends, so an error in a
  hot loop cannot use up the key's rate limit.
- Caps what you log: strings at 8192 characters, nesting at 5 levels, 50 keys
  or items per level. A value that cannot be serialized becomes a string
  saying so; `None` values are left out.
- Never sends its own logs: what ureq and rustls log on the worker thread
  stays out of Fixroom, whichever logging integration you use.

## Options

`Options::new(key, host)` and chained setters, or the public fields with
`..Default::default()`.

| Option | Default | |
| --- | --- | --- |
| `key` | required | The project's SDK key (`fxk_…`). |
| `host` | required | Fixroom's URL. |
| `service` | key name | `service.name` for grouping. |
| `environment` | key's environment | `deployment.environment`. |
| `release` | | `service.version`. |
| `resource` | | More attributes sent once per batch. |
| `attributes` | | Attributes on every record. |
| `min_level` | `Level::Debug` | `Trace` … `Fatal`. |
| `capture_panics` | `true` | Panics as `fatal` records. |
| `flush_interval` | 2 s | |
| `max_batch_size` | 50 | At most 1000. |
| `max_queue_size` | 1000 | |
| `dedupe` | `true` | For `error` and `fatal` records; window `dedupe_window` (60 s). |
| `before_send` | | `\|record\| Some(record)` to change, `None` to drop. |
| `enabled` | `true` | `false` makes every call a no-op. Missing `key` or `host` does too, with one warning. |
| `debug` | `false` | Print what the SDK is doing to stderr. |

The resource also carries `process.runtime.name` (`rust`),
`process.runtime.version` (the compiler that built the app), `process.pid`
and `host.name` (from `HOSTNAME`, `COMPUTERNAME` or `/etc/hostname`; left out
when none is set, as on macOS).

## Logging

The macros take a message (anything `Into<String>`, such as a `format!`) and
then attributes:

```rust
fixroom::info!("checkout done", order_id = id, total = 12.5, cart = cart); // any serde::Serialize value
fixroom::warn!("slow query", "db.table" => "orders", ms = 1200);           // string keys for dotted names
fixroom::error!("payment failed", error = %err, kind = ?err.kind());       // % for Display, ? for Debug
fixroom::debug!(logger: request_log, "cache miss", key = %key);           // through a Logger
```

`trace!`, `debug!`, `info!`, `warn!`, `error!` and `fatal!` (which only
logs). The functions do the same with any attributes that convert into a
JSON object: `()`, `fixroom::json!({ … })`, a `serde_json::Map`, or pairs
such as `[("order.id", 42)]`.

```rust
fixroom::info("order placed", fixroom::json!({ "order.id": 42, "items": 3 }));
let log = fixroom::logger().with([("request.id", request_id)]);
log.info("request done", [("status", 200)]);
```

Attribute precedence, lowest to highest: the user, `set_attributes`, the
logger's `with()`, the call's own.

A `Client` is the same thing without the global: `Client::new(options)`,
`client.logger()`, `client.flush(timeout)`, `client.close(timeout)`,
`client.stats()`. Use one to log to a second project.

## Errors and panics

```rust
fixroom::capture_error(&err, ());                      // at error
fixroom::capture_error_at(fixroom::Level::Fatal, &err, [("job", "sync")]);
fixroom::capture_error(&*boxed, ());                   // Box<dyn Error>
fixroom::capture_error(&*anyhow_err, ());             // anyhow::Error
```

The record's `exception` has the error's type (`io::Error`, `BillingError`),
its message, and a stack: a backtrace of where it was captured, with each
`source()` appended as `Caused by: …`. For a `dyn Error`, the type is taken
from the start of its `Debug`, which for a derived `Debug` is the type or
variant name. Rust errors move as they propagate, so the SDK cannot tell that
two captures are the same value; capture at one place (the request handler,
the job runner), and dedupe collapses repeats.

Panics need nothing more than `init()`. A panic inside `before_send` is not
reported (the record is sent unchanged), and neither is one on the SDK's own
thread.

## tracing

With the `tracing` feature, `fixroom::tracing::layer()` sends `tracing`
events:

```rust
use tracing_subscriber::prelude::*;

let _guard = fixroom::init(fixroom::Options::new(key, "https://fixroom.example.com").service("api"));
tracing_subscriber::registry()
    .with(tracing_subscriber::fmt::layer())
    .with(fixroom::tracing::layer())
    .init();

tracing::info!(order_id = 42, "checkout done");
tracing::error!(error = &err as &dyn std::error::Error, "payment failed"); // becomes the exception
```

The event's `message` is the message and its other fields are attributes,
together with the fields of the spans it is in (inner spans win, the event's
own fields win over both). The target is `log.logger`, the file and line are
`code.filepath` and `code.lineno`. Filter with the subscriber's own filters
(`fixroom::tracing::layer().with_filter(LevelFilter::INFO)`) or `min_level`.

axum, actix-web and other tower-based servers get request logs through this
layer from `tower_http::trace::TraceLayer`: add
`.layer(tower_http::trace::TraceLayer::new_for_http())` to the router, and the
request span's fields (method, uri) are on everything logged while handling
it.

## log

With the `log` feature:

```rust
let _guard = fixroom::init(options);
fixroom::log::init(log::LevelFilter::Info)?;
log::warn!(ms = 1200; "slow query"); // key-values become attributes
```

`log` takes one logger per process. To keep printing to the terminal, hand the
other logger to Fixroom's, which passes every record on to it:

```rust
fixroom::log::FixroomLogger::new(log::LevelFilter::Info)
    .forward_to(Box::new(env_logger::Builder::from_default_env().build()))
    .install()?;
```

## Feedback

Let users report a problem from inside the app, and it arrives in Fixroom's
Tickets Room linked to the logs that came before it:

```rust
match fixroom::feedback(fixroom::Feedback::new(form.message).email(form.email)) {
    Ok(ticket_id) => println!("thanks, {ticket_id}"),
    Err(err) => eprintln!("not sent: {err}"), // err.status: Some(403) when the project does not accept feedback
}
```

What is queued is sent first. The ticket carries the resource and the user
from `set_user()`. `feedback()` blocks until Fixroom answers, so in async code
call it from `tokio::task::spawn_blocking`. It never panics. The project must
accept in-app feedback (Tickets Room → In-app feedback), and each key may open
30 tickets an hour (past that, 429).

## Keys

A key belongs to one Fixroom project, and it alone decides where records are
stored. It can only add logs to that project, under its rate limit. Rotate it
from the project's Logs Monitoring tab if it leaks; the old key stops at once.
Use a key per service: each has its own rate limit and shows as its own
service.

## Install

From crates.io:

```sh
cargo add fixroom
```

With the tracing layer: `cargo add fixroom --features tracing` (or
`--features log`). The crate needs Rust 1.85 or newer.

Or from your own Fixroom host, which serves the crate it was built with from
its own Cargo registry at `<FIXROOM_PUBLIC_URL>/sdk/cargo/`. Add the
registry and the crate (the project's Logs Monitoring tab → Setup guide
shows the command with the real address):

```sh
mkdir -p .cargo && (grep -qs '^\[registries\.fixroom\]' .cargo/config.toml || printf '[registries.fixroom]\nindex = "sparse+https://fixroom.example.com/sdk/cargo/"\n' >> .cargo/config.toml) && cargo add fixroom --registry fixroom
```

Cargo.toml then has

```toml
fixroom = { version = "0.1.2", registry = "fixroom" }
```

Commit `.cargo/config.toml`, so CI finds the registry.

### Releasing a version

Bump `version` in `Cargo.toml`, then push a `v<version>` tag: the release
workflow tests the crate and publishes it to crates.io. A version never
changes once released. The wire format and behaviour every Fixroom SDK
shares are in [PROTOCOL.md](PROTOCOL.md).
