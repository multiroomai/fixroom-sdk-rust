//! A fake Fixroom: an HTTP server on a local port that records each request
//! and answers what the test scripted, or what Fixroom would.

#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub struct Request {
    pub path: String,
    /// Lowercase names.
    pub headers: HashMap<String, String>,
    pub body: Value,
}

impl Request {
    pub fn logs(&self) -> &Vec<Value> {
        self.body["logs"].as_array().expect("a logs request")
    }
}

struct Scripted {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

#[derive(Default)]
struct Shared {
    requests: Mutex<Vec<Request>>,
    arrived: Condvar,
    scripted: Mutex<VecDeque<Scripted>>,
}

pub struct FakeFixroom {
    pub url: String,
    shared: Arc<Shared>,
}

impl FakeFixroom {
    pub fn start() -> FakeFixroom {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let shared = Arc::new(Shared::default());
        let server = Arc::clone(&shared);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let server = Arc::clone(&server);
                thread::spawn(move || serve(stream, &server));
            }
        });
        FakeFixroom { url, shared }
    }

    /// The next request is answered with this, whatever it is.
    pub fn respond(&self, status: u16, headers: &[(&str, &str)], body: &str) {
        self.shared.scripted.lock().unwrap().push_back(Scripted {
            status,
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: body.to_owned(),
        });
    }

    pub fn requests(&self) -> Vec<Request> {
        self.shared.requests.lock().unwrap().clone()
    }

    /// Waits until at least `count` requests arrived.
    pub fn wait_for(&self, count: usize, timeout: Duration) -> Vec<Request> {
        let deadline = Instant::now() + timeout;
        let mut requests = self.shared.requests.lock().unwrap();
        while requests.len() < count {
            let now = Instant::now();
            assert!(
                now < deadline,
                "expected {count} request(s), got {}: {:#?}",
                requests.len(),
                *requests
            );
            requests = self
                .shared
                .arrived
                .wait_timeout(requests, deadline - now)
                .unwrap()
                .0;
        }
        requests.clone()
    }

    /// Every record received so far, in order.
    pub fn records(&self) -> Vec<Value> {
        self.requests()
            .iter()
            .filter(|r| r.path.ends_with("/logs"))
            .flat_map(|r| r.logs().clone())
            .collect()
    }
}

fn serve(stream: TcpStream, shared: &Shared) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("")
        .to_owned();
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);

    let scripted = shared.scripted.lock().unwrap().pop_front();
    let answer = scripted.unwrap_or_else(|| {
        if path.ends_with("/feedback") {
            Scripted {
                status: 201,
                headers: vec![],
                body: json!({ "id": "tkt_1" }).to_string(),
            }
        } else {
            let accepted = body["logs"].as_array().map_or(0, Vec::len);
            Scripted {
                status: 200,
                headers: vec![],
                body: json!({ "accepted": accepted, "dropped": 0 }).to_string(),
            }
        }
    });
    {
        let mut requests = shared.requests.lock().unwrap();
        requests.push(Request {
            path,
            headers,
            body,
        });
        shared.arrived.notify_all();
    }
    let mut response = format!(
        "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        answer.status,
        answer.body.len()
    );
    for (name, value) in &answer.headers {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str("\r\n");
    response.push_str(&answer.body);
    let mut stream = stream;
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

pub fn options(fake: &FakeFixroom) -> fixroom::Options {
    fixroom::Options::new("fxk_test", fake.url.clone())
        .service("checkout")
        .environment("test")
        .release("abc123")
        .capture_panics(false)
        // Long enough that only a full batch or a flush sends, unless a test
        // sets its own.
        .flush_interval(Duration::from_secs(30))
}

pub const WAIT: Duration = Duration::from_secs(10);
