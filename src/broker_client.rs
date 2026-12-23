//! Blocking HTTP client for the broker's `POST /command` endpoint.
//!
//! Mirrors the legacy `call_broker()` in `mcp_server.py`: it posts
//! `{"command", "params", "timeout"}` with the `X-Zen-Mcp-Token` header,
//! waits for the bridge to answer, and maps every failure mode onto the same
//! `(ok, value)` pair the Python server produced.
//!

use crate::http;
use serde_json::{json, Value};
use std::io;
use std::time::Duration;

/// Default broker base URL, matching the legacy environment default.
pub const DEFAULT_BROKER: &str = "http://127.0.0.1:8765";
/// Default shared token, matching the legacy environment default.
pub const DEFAULT_TOKEN: &str = "zen-cli-local";
/// Default per-command timeout handed to the broker, in seconds.
pub const COMMAND_TIMEOUT_SECS: u64 = 45;

/// A broker endpoint plus its shared token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrokerClient {
    broker: String,
    token: String,
}

impl BrokerClient {
    /// Build a client for `broker` (e.g. `http://127.0.0.1:8765`).
    pub fn new(broker: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            broker: broker.into(),
            token: token.into(),
        }
    }

    /// Invoke `command` with `params`, returning `(ok, value)` exactly like the
    /// legacy `call_broker()`.
    pub fn call(&self, command: &str, params: Value, timeout_secs: u64) -> (bool, Value) {
        let (endpoint, base_path) = split_url(&self.broker);
        let path = format!("{base_path}/command");
        let body = json!({
            "command": command,
            "params": params,
            "timeout": timeout_secs,
        })
        .to_string();

        let timeout = Duration::from_secs(timeout_secs + 5);
        let response = match http::post_json(
            &endpoint,
            &path,
            &[
                ("Content-Type", "application/json"),
                ("X-Zen-Mcp-Token", &self.token),
            ],
            body.as_bytes(),
            timeout,
        ) {
            Ok(response) => response,
            Err(err) => {
                return (false, Value::String(self.unreachable_message(&err)));
            }
        };

        let parsed = serde_json::from_slice::<Value>(&response.body);
        if response.status >= 400 {
            // Legacy HTTPError path: read the JSON error body if possible.
            return match parsed {
                Ok(payload) => interpret(payload),
                Err(_) => (
                    false,
                    Value::String(format!("broker HTTP {}", response.status)),
                ),
            };
        }
        match parsed {
            Ok(payload) => interpret(payload),
            Err(err) => (
                false,
                Value::String(format!(
                    "cannot reach broker at {}: {}",
                    self.broker,
                    python_json_error(&response.body, &err)
                )),
            ),
        }
    }

    fn unreachable_message(&self, err: &io::Error) -> String {
        let detail = match err.kind() {
            io::ErrorKind::ConnectionRefused => {
                "<urlopen error [Errno 111] Connection refused>".to_string()
            }
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
                "<urlopen error timed out>".to_string()
            }
            _ => format!("<urlopen error {err}>"),
        };
        format!("cannot reach broker at {}: {detail}", self.broker)
    }
}

/// Split `http://host:port/base` into `(host:port, /base)`.
fn split_url(url: &str) -> (String, String) {
    let rest = url.strip_prefix("http://").unwrap_or(url);
    match rest.split_once('/') {
        Some((authority, path)) => (authority.to_string(), format!("/{path}")),
        None => (rest.to_string(), String::new()),
    }
}

/// Apply the legacy `payload.get("ok")` / `payload.get("result")` logic.
fn interpret(payload: Value) -> (bool, Value) {
    let Value::Object(map) = payload else {
        return (
            false,
            Value::String("broker returned a non-object payload".to_string()),
        );
    };
    if python_truthy(map.get("ok")) {
        (true, map.get("result").cloned().unwrap_or(Value::Null))
    } else {
        let error = map
            .get("error")
            .cloned()
            .unwrap_or_else(|| Value::String("unknown broker error".to_string()));
        (false, error)
    }
}

/// Python truthiness for JSON values.
fn python_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().map(|n| n != 0.0).unwrap_or(true),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

/// Best-effort rendering of a JSON decode failure with the same shape as the
/// Python exception text (the exact wording of serde's error differs).
fn python_json_error(body: &[u8], err: &serde_json::Error) -> String {
    let text = String::from_utf8_lossy(body);
    if text.trim().is_empty() {
        "Expecting value: line 1 column 1 (char 0)".to_string()
    } else {
        err.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Read, Write};
    use std::net::TcpListener;

    #[test]
    fn splits_broker_urls() {
        assert_eq!(
            split_url("http://127.0.0.1:8765"),
            ("127.0.0.1:8765".to_string(), String::new())
        );
        assert_eq!(
            split_url("http://127.0.0.1:9/base"),
            ("127.0.0.1:9".to_string(), "/base".to_string())
        );
        assert_eq!(
            split_url("127.0.0.1:1"),
            ("127.0.0.1:1".to_string(), String::new())
        );
    }

    #[test]
    fn interprets_payloads_like_python() {
        assert_eq!(
            interpret(json!({"ok": true, "result": {"a": 1}})),
            (true, json!({"a": 1}))
        );
        assert_eq!(interpret(json!({"ok": true})), (true, Value::Null));
        assert_eq!(
            interpret(json!({"ok": false, "error": "boom"})),
            (false, json!("boom"))
        );
        assert_eq!(
            interpret(json!({"ok": false})),
            (false, json!("unknown broker error"))
        );
        assert_eq!(interpret(json!({})), (false, json!("unknown broker error")));
        assert_eq!(
            interpret(json!([1, 2])),
            (false, json!("broker returned a non-object payload"))
        );
        assert_eq!(
            interpret(json!({"ok": "yes", "result": 3})),
            (true, json!(3))
        );
        assert_eq!(
            interpret(json!({"ok": 0, "error": null})),
            (false, Value::Null)
        );
    }

    #[test]
    fn formats_transport_errors_like_urllib() {
        let client = BrokerClient::new("http://h:1", "t");
        let timed_out =
            client.unreachable_message(&std::io::Error::from(std::io::ErrorKind::TimedOut));
        assert!(
            timed_out.contains("<urlopen error timed out>"),
            "{timed_out}"
        );
        let refused = client
            .unreachable_message(&std::io::Error::from(std::io::ErrorKind::ConnectionRefused));
        assert!(
            refused.contains("[Errno 111] Connection refused"),
            "{refused}"
        );
        let other = client.unreachable_message(&std::io::Error::other("boom"));
        assert!(other.contains("boom"), "{other}");
    }

    #[test]
    fn python_truthiness_matches_json_semantics() {
        assert!(!python_truthy(None));
        assert!(!python_truthy(Some(&Value::Null)));
        assert!(!python_truthy(Some(&json!(false))));
        assert!(!python_truthy(Some(&json!(0))));
        assert!(!python_truthy(Some(&json!(""))));
        assert!(!python_truthy(Some(&json!([]))));
        assert!(!python_truthy(Some(&json!({}))));
        assert!(python_truthy(Some(&json!(true))));
        assert!(python_truthy(Some(&json!(1))));
        assert!(python_truthy(Some(&json!("x"))));
        assert!(python_truthy(Some(&json!([0]))));
    }

    /// One-shot HTTP server that answers with `status` and `body`.
    fn serve_once(status: u16, body: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(value) = line.strip_prefix("Content-Length: ") {
                    length = value.trim().parse().unwrap();
                }
                request.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let mut payload = vec![0u8; length];
            reader.read_exact(&mut payload).unwrap();
            request.push_str(&String::from_utf8_lossy(&payload));
            let response = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            request
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn posts_command_and_reads_result() {
        let (url, handle) = serve_once(200, r#"{"ok":true,"result":{"tabs":2}}"#);
        let client = BrokerClient::new(url, "tok");
        let (ok, value) = client.call("list_tabs", json!({"workspace": "Work"}), 45);
        assert!(ok);
        assert_eq!(value, json!({"tabs": 2}));
        let request = handle.join().unwrap();
        assert!(request.starts_with("POST /command HTTP/1.1\r\n"));
        assert!(request.contains("X-Zen-Mcp-Token: tok\r\n"));
        assert!(request.contains(r#""command":"list_tabs""#));
        assert!(request.contains(r#""params":{"workspace":"Work"}"#));
        assert!(request.contains(r#""timeout":45"#));
    }

    #[test]
    fn maps_http_error_bodies() {
        let (url, handle) = serve_once(500, r#"{"ok":false,"error":"Error: workspace not found"}"#);
        let client = BrokerClient::new(url, "tok");
        assert_eq!(
            client.call("activate_workspace", json!({}), 45),
            (false, json!("Error: workspace not found"))
        );
        handle.join().unwrap();
    }

    #[test]
    fn falls_back_when_error_body_is_not_json() {
        let (url, handle) = serve_once(500, "<html>oops</html>");
        let client = BrokerClient::new(url, "tok");
        assert_eq!(
            client.call("introspect", json!({}), 45),
            (false, json!("broker HTTP 500"))
        );
        handle.join().unwrap();
    }

    #[test]
    fn reports_unreachable_broker() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let client = BrokerClient::new(format!("http://127.0.0.1:{port}"), "tok");
        let (ok, value) = client.call("ping", json!({}), 1);
        assert!(!ok);
        let message = value.as_str().expect("error message");
        assert!(message.starts_with(&format!("cannot reach broker at http://127.0.0.1:{port}: ")));
    }

    #[test]
    fn reports_bad_json_from_successful_response() {
        let (url, handle) = serve_once(200, "not json");
        let client = BrokerClient::new(url, "tok");
        let (ok, value) = client.call("introspect", json!({}), 45);
        assert!(!ok);
        assert!(value
            .as_str()
            .unwrap()
            .starts_with("cannot reach broker at "));
        handle.join().unwrap();
    }

    #[test]
    fn reports_empty_success_body_as_python_would() {
        let (url, handle) = serve_once(200, "");
        let client = BrokerClient::new(url, "tok");
        let (ok, value) = client.call("introspect", json!({}), 45);
        assert!(!ok);
        let message = value.as_str().unwrap();
        assert!(
            message.ends_with(": Expecting value: line 1 column 1 (char 0)"),
            "{message}"
        );
        handle.join().unwrap();
    }

    #[test]
    fn maps_non_object_error_payloads() {
        let (url, handle) = serve_once(400, "[1,2]");
        let client = BrokerClient::new(url, "tok");
        assert_eq!(
            client.call("x", json!({}), 45),
            (false, json!("broker returned a non-object payload"))
        );
        handle.join().unwrap();
    }

    #[test]
    fn maps_missing_error_field_to_the_legacy_default() {
        let (url, handle) = serve_once(200, r#"{"ok":false}"#);
        let client = BrokerClient::new(url, "tok");
        assert_eq!(
            client.call("x", json!({}), 45),
            (false, json!("unknown broker error"))
        );
        handle.join().unwrap();
    }

    #[test]
    fn call_returns_the_bridge_result() {
        let (url, handle) = serve_once(200, r#"{"ok":true,"result":"done"}"#);
        let client = BrokerClient::new(url, "tok");
        assert_eq!(
            client.call("close_tab", json!({"tab_id": "t1"}), 45),
            (true, json!("done"))
        );
        handle.join().unwrap();
    }
}
