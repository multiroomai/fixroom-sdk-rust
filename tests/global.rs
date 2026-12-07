//! The global client: `init`, the free functions and macros, panics and the
//! guard. One test, because they share the process's global client and
//! panic hook.

mod support;

use std::time::Duration;

use fixroom::{json, Feedback, User};
use serde::Serialize;
use support::{options, FakeFixroom, WAIT};

#[derive(Serialize)]
struct Cart {
    items: u32,
    coupon: Option<String>,
}

#[test]
fn init_macros_panics_and_the_guard() {
    // A logger made before init logs once init has run.
    let early = fixroom::child([("module", "early")]);
    early.info("before init is dropped", ());
    assert!(fixroom::client().is_none());
    assert!(fixroom::feedback(Feedback::new("x")).is_err());

    let fake = FakeFixroom::start();
    let guard = fixroom::init(
        options(&fake)
            .capture_panics(true)
            .min_level(fixroom::Level::Trace),
    );
    assert!(guard.client().is_enabled());

    fixroom::set_user(User::new("u_1"));
    fixroom::set_attributes([("tenant", "acme")]);
    let order_id = "o_42";
    let error = std::io::Error::other("card declined");
    let cart = Cart {
        items: 3,
        coupon: None,
    };
    fixroom::info!("checkout done", order_id = order_id, total = 12.5, "payment.provider" => "stripe", cart = cart);
    fixroom::warn!(format!("slow query {}", 7), ms = 1200, reason = %error, kind = ?error.kind(), "x.y" => %1, "x.z" => ?"q",);
    fixroom::error!("plain");
    fixroom::debug!(logger: early, "through a logger", step = 2);
    fixroom::trace("free function", ());
    fixroom::fatal("fatal only logs", json!({ "n": 1 }));
    fixroom::capture_error(&error, ());
    assert!(fixroom::flush(WAIT));

    let records = fake.records();
    let messages: Vec<&str> = records
        .iter()
        .map(|r| r["message"].as_str().unwrap())
        .collect();
    assert_eq!(
        messages,
        [
            "checkout done",
            "slow query 7",
            "plain",
            "through a logger",
            "free function",
            "fatal only logs",
            "io::Error: card declined"
        ]
    );
    assert_eq!(
        records[0]["attributes"],
        json!({
            "user.id": "u_1", "tenant": "acme", "order_id": "o_42", "total": 12.5,
            "payment.provider": "stripe", "cart": { "items": 3 },
        })
    );
    assert_eq!(records[1]["level"], "warn");
    assert_eq!(records[1]["attributes"]["reason"], "card declined");
    assert_eq!(records[1]["attributes"]["kind"], "Other");
    assert_eq!(records[1]["attributes"]["x.y"], "1");
    assert_eq!(records[1]["attributes"]["x.z"], "\"q\"");
    assert_eq!(records[3]["level"], "debug");
    assert_eq!(records[3]["attributes"]["module"], "early");
    assert_eq!(records[4]["level"], "trace");
    assert_eq!(records[5]["level"], "fatal");
    assert_eq!(records[6]["exception"]["type"], "io::Error");

    // A panic on another thread is reported as fatal, then the previous hook
    // (the default one, printing) runs and the thread unwinds as usual.
    let crashed = std::thread::Builder::new()
        .name("job-runner".into())
        .spawn(|| {
            let amount: Option<u32> = "not a number".parse().ok();
            amount.expect("amount is required")
        })
        .unwrap()
        .join();
    assert!(crashed.is_err());
    let records = fake.records();
    let panic = records.last().unwrap();
    assert_eq!(panic["level"], "fatal");
    assert_eq!(panic["event"], "exception");
    assert_eq!(panic["message"], "panic: amount is required");
    assert_eq!(panic["exception"]["type"], "panic");
    assert_eq!(panic["attributes"]["error.source"], "panic");
    assert_eq!(panic["attributes"]["thread.name"], "job-runner");
    assert_eq!(panic["attributes"]["code.filepath"], "tests/global.rs");
    assert!(panic["attributes"]["code.lineno"].as_u64().unwrap() > 0);
    assert_eq!(panic["attributes"]["user.id"], "u_1");
    let stack = panic["exception"]["stacktrace"].as_str().unwrap();
    assert!(stack.starts_with("panic: amount is required\n"), "{stack}");
    assert!(
        !stack.lines().nth(1).unwrap().contains("fixroom::"),
        "{stack}"
    );

    // Dropping the guard sends what is left and removes the global client.
    let before = fake.records().len();
    fixroom::info!("last words");
    drop(guard);
    assert_eq!(fake.records().len(), before + 1);
    assert!(fixroom::client().is_none());
    fixroom::info!("after the guard is ignored");
    assert!(fixroom::flush(Duration::from_millis(10)));
    assert_eq!(fake.records().len(), before + 1);
}
