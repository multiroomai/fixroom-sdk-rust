#![cfg(feature = "log")]

mod support;

use std::sync::{Arc, Mutex};

use support::{options, FakeFixroom, WAIT};

/// Stands in for env_logger: records what it was handed.
struct Terminal(Arc<Mutex<Vec<String>>>);

impl log::Log for Terminal {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        // Only this test's records: the worker's HTTP client logs at debug too,
        // which the terminal may print but Fixroom must not receive.
        metadata.level() <= log::Level::Debug && metadata.target() == "log_logger"
    }
    fn log(&self, record: &log::Record<'_>) {
        self.0.lock().unwrap().push(record.args().to_string());
    }
    fn flush(&self) {}
}

#[test]
fn log_records_go_to_fixroom_and_the_forwarded_logger() {
    let fake = FakeFixroom::start();
    let _guard = fixroom::init(options(&fake));
    let printed = Arc::new(Mutex::new(Vec::new()));
    fixroom::log::FixroomLogger::new(log::LevelFilter::Info)
        .forward_to(Box::new(Terminal(Arc::clone(&printed))))
        .install()
        .unwrap();

    log::warn!(ms = 1200, table = "orders", ratio = 0.5, cached = false; "slow query");
    log::debug!("only printed");
    log::trace!("neither");
    assert!(fixroom::flush(WAIT));

    let records = fake.records();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record["level"], "warn");
    assert_eq!(record["message"], "slow query");
    assert_eq!(record["attributes"]["ms"], 1200);
    assert_eq!(record["attributes"]["table"], "orders");
    assert_eq!(record["attributes"]["ratio"], 0.5);
    assert_eq!(record["attributes"]["cached"], false);
    assert_eq!(record["attributes"]["log.logger"], "log_logger");
    assert_eq!(record["attributes"]["code.filepath"], "tests/log_logger.rs");
    assert_eq!(
        *printed.lock().unwrap(),
        vec!["slow query".to_owned(), "only printed".to_owned()]
    );
}
