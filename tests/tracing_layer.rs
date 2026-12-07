#![cfg(feature = "tracing")]

mod support;

use fixroom::Client;
use serde_json::json;
use support::{options, FakeFixroom, WAIT};
use tracing_subscriber::prelude::*;

#[derive(Debug)]
struct Declined;

impl std::fmt::Display for Declined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("card declined")
    }
}

impl std::error::Error for Declined {}

#[test]
fn events_become_records_with_span_fields() {
    let fake = FakeFixroom::start();
    let client = Client::new(options(&fake).min_level(fixroom::Level::Trace));
    let subscriber =
        tracing_subscriber::registry().with(fixroom::tracing::FixroomLayer::with_client(&client));

    tracing::subscriber::with_default(subscriber, || {
        let request = tracing::info_span!("request", request_id = "r_1", route = "/checkout");
        let _entered = request.enter();
        let charge =
            tracing::debug_span!("charge", route = "/inner", attempt = tracing::field::Empty);
        let _charge = charge.enter();
        charge.record("attempt", 2);

        tracing::info!(
            order_id = 42,
            total = 12.5,
            paid = true,
            "checkout {}",
            "done"
        );
        let error = Declined;
        tracing::error!(error = &error as &dyn std::error::Error, "payment failed");
        tracing::warn!(target: "billing", error = &error as &dyn std::error::Error);
        tracing::trace!(route = "/event", "event wins");
    });
    assert!(client.flush(WAIT));

    let records = fake.records();
    assert_eq!(records.len(), 4);
    let first = &records[0];
    assert_eq!(first["level"], "info");
    assert_eq!(first["message"], "checkout done");
    let attributes = &first["attributes"];
    assert_eq!(attributes["order_id"], 42);
    assert_eq!(attributes["total"], 12.5);
    assert_eq!(attributes["paid"], true);
    assert_eq!(attributes["request_id"], "r_1");
    assert_eq!(attributes["route"], "/inner", "the inner span wins");
    assert_eq!(attributes["attempt"], 2);
    assert_eq!(attributes["log.logger"], "tracing_layer");
    assert_eq!(attributes["code.filepath"], "tests/tracing_layer.rs");
    assert!(attributes["code.lineno"].as_u64().unwrap() > 0);

    let failed = &records[1];
    assert_eq!(failed["level"], "error");
    assert_eq!(failed["message"], "payment failed");
    assert_eq!(failed["exception"]["type"], "Declined");
    assert_eq!(failed["exception"]["message"], "card declined");
    assert!(failed["exception"]["stacktrace"]
        .as_str()
        .unwrap()
        .contains("at tests/tracing_layer.rs:"));
    assert_eq!(failed["attributes"]["error"], "card declined");

    // No message: the exception is the message.
    assert_eq!(records[2]["message"], "Declined: card declined");
    assert_eq!(records[2]["attributes"]["log.logger"], "billing");

    assert_eq!(records[3]["level"], "trace");
    assert_eq!(records[3]["attributes"]["route"], json!("/event"));
    client.close(WAIT);
}
