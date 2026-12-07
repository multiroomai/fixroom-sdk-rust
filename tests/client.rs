mod support;

use std::time::{Duration, Instant};

use fixroom::{json, Client, Feedback, Level, User};
use serde_json::Value;
use support::{options, FakeFixroom, WAIT};

#[test]
fn sends_a_batch_with_the_resource_and_the_key() {
    let fake = FakeFixroom::start();
    let client = Client::new(options(&fake).resource([("team", "payments")]));
    client
        .logger()
        .info("order placed", json!({ "order.id": "o_1", "total": 12.5 }));
    assert!(client.flush(WAIT));

    let requests = fake.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.path, "/api/sdk/v1/logs");
    assert_eq!(request.headers["authorization"], "Bearer fxk_test");
    assert_eq!(request.headers["content-type"], "application/json");
    assert_eq!(
        request.body["sdk"],
        json!({ "name": "fixroom-rust", "version": env!("CARGO_PKG_VERSION") })
    );
    let resource = &request.body["resource"];
    assert_eq!(resource["service.name"], "checkout");
    assert_eq!(resource["deployment.environment"], "test");
    assert_eq!(resource["service.version"], "abc123");
    assert_eq!(resource["process.runtime.name"], "rust");
    assert!(resource["process.runtime.version"]
        .as_str()
        .is_some_and(|v| v.starts_with("1.")));
    assert_eq!(resource["process.pid"], std::process::id());
    assert_eq!(resource["team"], "payments");

    let record = &request.logs()[0];
    assert_eq!(record["level"], "info");
    assert_eq!(record["message"], "order placed");
    assert_eq!(
        record["attributes"],
        json!({ "order.id": "o_1", "total": 12.5 })
    );
    assert!(record["timestamp"].as_u64().unwrap() > 1_700_000_000_000);
    assert!(record.get("exception").is_none());
    assert_eq!(client.stats().sent, 1);
    client.close(WAIT);
}

#[test]
fn attributes_precedence_user_then_context_then_logger_then_record() {
    let fake = FakeFixroom::start();
    let client = Client::new(options(&fake).attributes([("tenant", "init"), ("from", "init")]));
    client.set_user(
        User::new(9)
            .email("ana@example.com")
            .username("ana")
            .extra("plan", "pro"),
    );
    client.set_attributes(json!({ "tenant": "acme", "from": "context", "gone": "x" }));
    client.set_attributes(json!({ "gone": null }));
    let logger = client
        .logger()
        .with([("from", "logger"), ("module", "billing")]);
    logger.warn("slow", json!({ "user.id": "record wins" }));
    client.set_user(None);
    logger.debug("after sign-out", ());
    assert!(client.flush(WAIT));

    let records = fake.records();
    assert_eq!(
        records[0]["attributes"],
        json!({
            "user.id": "record wins", "user.email": "ana@example.com", "user.name": "ana", "user.plan": "pro",
            "tenant": "acme", "from": "logger", "module": "billing",
        })
    );
    assert_eq!(
        records[1]["attributes"],
        json!({ "tenant": "acme", "from": "logger", "module": "billing" })
    );
    client.close(WAIT);
}

#[test]
fn a_full_batch_is_sent_without_waiting_for_the_interval() {
    let fake = FakeFixroom::start();
    let client = Client::new(options(&fake).max_batch_size(3));
    for i in 0..3 {
        client.logger().info(format!("line {i}"), ());
    }
    let requests = fake.wait_for(1, WAIT);
    assert_eq!(requests[0].logs().len(), 3);
    client.close(WAIT);
}

#[test]
fn the_interval_sends_what_waits() {
    let fake = FakeFixroom::start();
    let client = Client::new(options(&fake).flush_interval(Duration::from_millis(100)));
    client.logger().info("one", ());
    let requests = fake.wait_for(1, WAIT);
    assert_eq!(requests[0].logs()[0]["message"], "one");
    client.close(WAIT);
}

#[test]
fn retries_after_a_503_honouring_retry_after() {
    let fake = FakeFixroom::start();
    fake.respond(503, &[("Retry-After", "1")], "{}");
    let client = Client::new(options(&fake).flush_interval(Duration::from_millis(100)));
    client.logger().error("boom", ());
    let started = Instant::now();
    assert!(!client.flush(WAIT), "the first attempt is answered 503");
    assert_eq!(client.stats().queued, 1);
    // The worker sends again once Retry-After has passed, unprompted.
    let requests = fake.wait_for(2, WAIT);
    assert!(started.elapsed() >= Duration::from_millis(900));
    assert_eq!(requests[1].logs()[0]["message"], "boom");
    // The fake records a request before it answers; the count follows the answer.
    assert!(client.flush(WAIT));
    let stats = client.stats();
    assert_eq!((stats.sent, stats.queued), (1, 0));
    client.close(WAIT);
}

#[test]
fn a_401_drops_the_batch_without_retrying() {
    let fake = FakeFixroom::start();
    fake.respond(401, &[], r#"{"error":"unknown key"}"#);
    let client = Client::new(options(&fake));
    client.logger().info("a", ());
    client.logger().info("b", ());
    assert!(client.flush(WAIT));
    let stats = client.stats();
    assert_eq!((stats.failed, stats.queued, stats.sent), (2, 0, 0));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(fake.requests().len(), 1);
    client.close(WAIT);
}

#[test]
fn a_full_queue_drops_the_oldest() {
    let fake = FakeFixroom::start();
    let client = Client::new(options(&fake).max_queue_size(3).max_batch_size(100));
    for i in 0..5 {
        client.logger().info(format!("line {i}"), ());
    }
    assert_eq!(client.stats().dropped, 2);
    assert!(client.flush(WAIT));
    let messages: Vec<Value> = fake
        .records()
        .iter()
        .map(|r| r["message"].clone())
        .collect();
    assert_eq!(
        messages,
        vec![json!("line 2"), json!("line 3"), json!("line 4")]
    );
    client.close(WAIT);
}

#[test]
fn dedupe_counts_repeats_and_sends_one_record_for_them() {
    let fake = FakeFixroom::start();
    let client = Client::new(options(&fake));
    for _ in 0..3 {
        client
            .logger()
            .error("payment failed", json!({ "order.id": 1 }));
    }
    client.logger().warn("not an error", ());
    client.logger().warn("not an error", ());
    assert!(client.flush(WAIT));
    assert_eq!(fake.records().len(), 3, "one error and both warnings");
    assert_eq!(client.stats().repeated, 2);

    // Closing reports what the window held.
    assert!(client.close(WAIT));
    let records = fake.records();
    let repeat = records.last().unwrap();
    assert_eq!(repeat["message"], "payment failed");
    assert_eq!(repeat["attributes"]["log.repeated"], 2);
    assert_eq!(repeat["attributes"]["log.repeated_window_ms"], 60_000);
    assert_eq!(repeat["attributes"]["order.id"], 1);
}

#[test]
fn dedupe_sends_the_count_when_the_window_ends() {
    let fake = FakeFixroom::start();
    let client = Client::new(
        options(&fake)
            .dedupe_window(Duration::from_millis(200))
            .flush_interval(Duration::from_millis(50)),
    );
    client.logger().error("again", ());
    client.logger().error("again", ());
    let requests = fake.wait_for(2, WAIT);
    let records: Vec<&Value> = requests.iter().flat_map(|r| r.logs()).collect();
    assert_eq!(records.len(), 2);
    assert_eq!(records[1]["attributes"]["log.repeated"], 1);
    client.close(WAIT);
}

#[test]
fn before_send_changes_or_drops_records() {
    let fake = FakeFixroom::start();
    let client = Client::new(options(&fake).before_send(|mut record| {
        if record.message.contains("secret") {
            return None;
        }
        record.attributes.insert("redacted".into(), true.into());
        Some(record)
    }));
    client.logger().info("kept", ());
    client.logger().info("a secret", ());
    assert!(client.flush(WAIT));
    let records = fake.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["attributes"]["redacted"], true);
    client.close(WAIT);
}

#[test]
fn the_min_level_filters_records() {
    let fake = FakeFixroom::start();
    let client = Client::new(options(&fake).min_level(Level::Warn));
    client.logger().info("dropped", ());
    client.logger().warn("kept", ());
    assert!(client.flush(WAIT));
    assert_eq!(fake.records().len(), 1);
    client.close(WAIT);
}

#[derive(Debug)]
struct ChargeError {
    source: std::io::Error,
}

impl std::fmt::Display for ChargeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("could not charge the card")
    }
}

impl std::error::Error for ChargeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

#[test]
fn capture_error_sends_type_message_backtrace_and_causes() {
    let fake = FakeFixroom::start();
    let client = Client::new(options(&fake));
    let error = ChargeError {
        source: std::io::Error::other("connection reset"),
    };
    client.logger().capture_error(&error, [("order.id", "o_1")]);
    let boxed: Box<dyn std::error::Error> = Box::new(std::io::Error::other("disk full"));
    client.logger().capture_error_at(Level::Warn, &*boxed, ());
    assert!(client.flush(WAIT));

    let records = fake.records();
    let record = &records[0];
    assert_eq!(record["level"], "error");
    assert_eq!(record["event"], "exception");
    assert_eq!(record["message"], "ChargeError: could not charge the card");
    assert_eq!(record["attributes"]["order.id"], "o_1");
    let exception = &record["exception"];
    assert_eq!(exception["type"], "ChargeError");
    assert_eq!(exception["message"], "could not charge the card");
    let stack = exception["stacktrace"].as_str().unwrap();
    assert!(
        stack.starts_with("ChargeError: could not charge the card\n"),
        "{stack}"
    );
    assert!(stack.ends_with("\nCaused by: connection reset"), "{stack}");
    // The first frame is this test, not the SDK or the backtrace machinery.
    let first_frame = stack.lines().nth(1).unwrap();
    assert!(
        first_frame.contains("client::capture_error_sends"),
        "{stack}"
    );

    // `dyn Error` takes its type from its Debug: io::Error's is `Custom { … }`.
    assert_eq!(records[1]["level"], "warn");
    assert_eq!(records[1]["exception"]["message"], "disk full");
    client.close(WAIT);
}

#[test]
fn long_strings_are_capped() {
    let fake = FakeFixroom::start();
    let client = Client::new(options(&fake));
    client
        .logger()
        .info("long", json!({ "body": "x".repeat(10_000) }));
    assert!(client.flush(WAIT));
    let body = fake.records()[0]["attributes"]["body"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(body.chars().count(), 8_193);
    client.close(WAIT);
}

#[test]
fn feedback_sends_the_queue_first_and_returns_the_ticket() {
    let fake = FakeFixroom::start();
    let client = Client::new(options(&fake));
    client.set_user(User::new("u_9").email("ana@example.com"));
    client.logger().info("opened the invoice", ());
    let result = client.feedback(
        Feedback::new("  The total is wrong  ")
            .subject("Wrong total")
            .name("Ana"),
    );
    assert_eq!(result, Ok("tkt_1".to_owned()));

    let requests = fake.requests();
    assert_eq!(requests[0].path, "/api/sdk/v1/logs");
    let request = &requests[1];
    assert_eq!(request.path, "/api/sdk/v1/feedback");
    assert_eq!(request.headers["authorization"], "Bearer fxk_test");
    assert_eq!(request.body["message"], "The total is wrong");
    assert_eq!(request.body["subject"], "Wrong total");
    assert_eq!(request.body["name"], "Ana");
    assert!(request.body.get("email").is_none());
    assert_eq!(request.body["sdk"]["name"], "fixroom-rust");
    assert_eq!(request.body["resource"]["service.name"], "checkout");
    assert_eq!(
        request.body["user"],
        json!({ "user.id": "u_9", "user.email": "ana@example.com" })
    );
    client.close(WAIT);
}

#[test]
fn feedback_reports_refusals_and_bad_input() {
    let fake = FakeFixroom::start();
    let client = Client::new(options(&fake));
    fake.respond(
        403,
        &[],
        r#"{"error":"This project does not accept feedback."}"#,
    );
    let error = client.feedback(Feedback::new("hello")).unwrap_err();
    assert_eq!(error.status, Some(403));
    assert_eq!(error.message, "This project does not accept feedback.");
    let error = client.feedback(Feedback::new("   ")).unwrap_err();
    assert_eq!(
        (error.status, error.message.as_str()),
        (None, "Feedback needs a message.")
    );
    client.close(WAIT);

    let unreachable =
        Client::new(fixroom::Options::new("fxk_test", "http://127.0.0.1:9").capture_panics(false));
    let error = unreachable.feedback(Feedback::new("hello")).unwrap_err();
    assert_eq!(error.message, "Fixroom is unreachable.");
    unreachable.close(Duration::from_millis(100));
}

#[test]
fn a_client_without_key_or_host_does_nothing() {
    let client = Client::new(fixroom::Options::default());
    assert!(!client.is_enabled());
    client.logger().error("ignored", ());
    assert_eq!(client.stats().queued, 0);
    assert!(client.flush(Duration::from_millis(10)));
    assert!(client.feedback(Feedback::new("x")).is_err());

    let off = Client::new(fixroom::Options::new("fxk_test", "http://127.0.0.1:9").enabled(false));
    assert!(!off.is_enabled());
}

#[test]
fn closed_clients_ignore_records() {
    let fake = FakeFixroom::start();
    let client = Client::new(options(&fake));
    client.logger().info("before", ());
    assert!(client.close(WAIT));
    client.logger().info("after", ());
    assert_eq!(fake.records().len(), 1);
    assert_eq!(client.stats().queued, 0);
}
