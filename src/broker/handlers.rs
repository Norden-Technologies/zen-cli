//! HTTP routing for the broker: `/health`, `/poll`, `/command`, `/result`.
//!
//! The routing table, status codes, JSON field names and field order are the
//! legacy broker's contract with both the MCP server and the browser bridge.
//! Intentional fixes relative to the legacy implementation are marked with
//! `NOTE:` comments and documented in the migration blueprint.

use crate::broker::{new_command_id, BrokerState, Outcome};
use crate::http::{self, Request};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::time::Duration;

/// Default bind host.
pub const HOST_DEFAULT: &str = "127.0.0.1";
/// Default bind port.
pub const PORT_DEFAULT: u16 = 8765;
/// Default shared token.
pub const TOKEN_DEFAULT: &str = "zen-cli-local";
/// Message returned when the bridge never answers.
pub const TIMEOUT_MESSAGE: &str =
    "timed out waiting for the browser bridge (is Zen running with the zen-bridge script loaded?)";

/// Broker configuration read from the environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrokerConfig {
    /// Interface to bind.
    pub host: String,
    /// TCP port to bind.
    pub port: u16,
    /// Shared token required on privileged routes.
    pub token: String,
}

impl BrokerConfig {
    /// Read `ZEN_CLI_HOST`, `ZEN_CLI_PORT` and `ZEN_CLI_TOKEN` with legacy
    /// defaults. Returns an error for an invalid port.
    pub fn from_env() -> Result<Self, String> {
        let host = std::env::var("ZEN_CLI_HOST").unwrap_or_else(|_| HOST_DEFAULT.to_string());
        let port_text = std::env::var("ZEN_CLI_PORT").unwrap_or_else(|_| PORT_DEFAULT.to_string());
        let port = port_text
            .parse::<u16>()
            .map_err(|_| format!("invalid ZEN_CLI_PORT: {port_text}"))?;
        let token = std::env::var("ZEN_CLI_TOKEN").unwrap_or_else(|_| TOKEN_DEFAULT.to_string());
        Ok(Self { host, port, token })
    }
}

/// One HTTP reply: status plus JSON body (`None` for bodyless replies).
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    /// HTTP status code.
    pub status: u16,
    /// JSON body, or `None` for a bodyless 204.
    pub body: Option<Value>,
}

impl Reply {
    /// A JSON reply.
    pub fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            body: Some(body),
        }
    }

    /// A bodyless 204 reply (NOTE: the legacy broker wrote `{}` with a body,
    /// which violates RFC 9110 for 204 responses).
    pub fn no_content() -> Self {
        Self {
            status: 204,
            body: None,
        }
    }

    /// Serialize the body with Python-compatible JSON formatting.
    pub fn body_bytes(&self) -> Vec<u8> {
        match &self.body {
            Some(body) => crate::pyjson::to_compact(body).into_bytes(),
            None => Vec::new(),
        }
    }
}

fn unauthorized() -> Reply {
    Reply::json(401, json!({"error": "unauthorized"}))
}

fn not_found() -> Reply {
    Reply::json(404, json!({"error": "not found"}))
}

fn bad_request(message: impl Into<String>) -> Reply {
    Reply::json(400, json!({"error": message.into()}))
}

/// Constant-time byte comparison (replacement for `hmac.compare_digest`).
pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        difference |= a ^ b;
    }
    difference == 0
}

/// Percent-decode a query-string component (`+` means space).
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => out.push(b' '),
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        index += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            byte => out.push(byte),
        }
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// First non-empty value of `key` in a raw query string, like Python's
/// `parse_qs(...).get(key, [default])[0]`.
pub fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        if percent_decode(name) == key {
            let value = percent_decode(value);
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

/// Request router holding the shared state.
#[derive(Debug)]
pub struct Broker {
    state: Arc<BrokerState>,
    token: String,
}

impl Broker {
    /// Build a router over `state` requiring `token` on privileged routes.
    pub fn new(state: Arc<BrokerState>, token: impl Into<String>) -> Self {
        Self {
            state,
            token: token.into(),
        }
    }

    /// Shared state handle.
    pub fn state(&self) -> &Arc<BrokerState> {
        &self.state
    }

    /// Route one parsed request.
    pub fn handle(&self, request: &Request) -> Reply {
        match request.method.as_str() {
            "OPTIONS" => Reply::no_content(),
            "GET" => match request.path() {
                "/health" => self.health(),
                "/poll" => self.poll(request),
                _ => not_found(),
            },
            "POST" => match request.path() {
                "/command" => self.command(request),
                "/result" => self.result(request),
                _ => not_found(),
            },
            _ => Reply::json(501, json!({"error": "unsupported method"})),
        }
    }

    fn authorized(&self, request: &Request) -> bool {
        let supplied = request.header("X-Zen-Mcp-Token").unwrap_or("");
        constant_time_eq(supplied.as_bytes(), self.token.as_bytes())
    }

    fn health(&self) -> Reply {
        let health = self.state.health();
        let mut body = Map::new();
        body.insert("ok".to_string(), json!(true));
        body.insert("queued".to_string(), json!(health.queued));
        body.insert("bridge".to_string(), json!(health.bridge));
        body.insert("bridge_age".to_string(), json!(health.bridge_age));
        Reply::json(200, Value::Object(body))
    }

    fn poll(&self, request: &Request) -> Reply {
        if !self.authorized(request) {
            return unauthorized();
        }
        let client =
            query_param(request.query(), "client").unwrap_or_else(|| "unknown".to_string());
        let commands = self.state.claim(&client);
        Reply::json(200, json!({"commands": commands}))
    }

    fn command(&self, request: &Request) -> Reply {
        if !self.authorized(request) {
            return unauthorized();
        }
        let body = match self.read_json(request) {
            Ok(body) => body,
            Err(message) => return bad_request(message),
        };
        let Some(Value::String(command)) = body.get("command") else {
            return bad_request("command is required");
        };
        if command.is_empty() {
            return bad_request("command is required");
        }
        let params = match body
            .get("params")
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()))
        {
            Value::Object(map) => map,
            _ => return bad_request("params must be an object"),
        };
        // NOTE: the legacy broker crashed with an HTML 500 on a non-numeric
        // timeout; a clean 400 keeps the contract while removing the crash.
        let Some(timeout) = parse_timeout(body.get("timeout")) else {
            return bad_request("timeout must be a number");
        };
        let clamped = timeout.clamp(1.0, 120.0);

        let id = new_command_id();
        self.state.submit(id.clone(), command.clone(), params);
        match self.state.wait(&id, Duration::from_secs_f64(clamped)) {
            Outcome::Completed {
                result,
                error,
                client,
            } => {
                let ok = error.is_none();
                let mut payload = Map::new();
                payload.insert("id".to_string(), json!(id));
                payload.insert("ok".to_string(), json!(ok));
                payload.insert("bridge".to_string(), json!(client));
                if ok {
                    payload.insert("result".to_string(), result.unwrap_or(Value::Null));
                } else {
                    payload.insert(
                        "error".to_string(),
                        json!(error.unwrap_or_else(|| "unknown bridge error".to_string())),
                    );
                }
                Reply::json(if ok { 200 } else { 500 }, Value::Object(payload))
            }
            Outcome::TimedOut { id } => Reply::json(
                504,
                json!({"id": id, "ok": false, "error": TIMEOUT_MESSAGE}),
            ),
        }
    }

    fn result(&self, request: &Request) -> Reply {
        if !self.authorized(request) {
            return unauthorized();
        }
        let body = match self.read_json(request) {
            Ok(body) => body,
            Err(message) => return bad_request(message),
        };
        // NOTE: legacy crashed (TypeError) on unhashable ids; every non-string
        // id now behaves like the hashable-miss path: 404.
        let Some(Value::String(id)) = body.get("id") else {
            return Reply::json(404, json!({"error": "unknown command id"}));
        };
        let id = id.clone();
        let ok = python_truthy(body.get("ok"));
        let (result, error) = if ok {
            (body.get("result").cloned(), None)
        } else {
            (
                None,
                Some(
                    body.get("error")
                        .map(value_to_display)
                        .unwrap_or_else(|| "unknown error".to_string()),
                ),
            )
        };
        if !self.state.complete(&id, ok, result, error) {
            return Reply::json(404, json!({"error": "unknown command id"}));
        }
        Reply::json(200, json!({"ok": true}))
    }

    /// Parse and validate a JSON-object request body like the legacy
    /// `_read_json` helper.
    fn read_json(&self, request: &Request) -> Result<Map<String, Value>, String> {
        let length = request.content_length.unwrap_or(0);
        if length == 0 {
            return Err("invalid body size".to_string());
        }
        if length > http::MAX_BODY {
            return Err("invalid body size".to_string());
        }
        let value: Value = serde_json::from_slice(&request.body)
            .map_err(|err| format!("JSON decode error: {err}"))?;
        match value {
            Value::Object(map) => Ok(map),
            _ => Err("body must be a JSON object".to_string()),
        }
    }
}

/// Python truthiness for a JSON value.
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

/// Render a JSON value the way Python's `str()` would for the common cases.
fn value_to_display(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => crate::pyjson::to_compact(other),
    }
}

/// Parse the `timeout` field: absent means 30, numbers/booleans/numeric
/// strings are accepted like Python's `float()`.
fn parse_timeout(value: Option<&Value>) -> Option<f64> {
    match value {
        None => Some(30.0),
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::Bool(flag)) => Some(if *flag { 1.0 } else { 0.0 }),
        Some(Value::String(text)) => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|parsed| !parsed.is_nan()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: &str, target: &str) -> Request {
        Request {
            method: method.to_string(),
            target: target.to_string(),
            version: "HTTP/1.1".to_string(),
            ..Request::default()
        }
    }

    fn authorized_get(target: &str) -> Request {
        let mut request = request("GET", target);
        request
            .headers
            .push(("X-Zen-Mcp-Token".to_string(), "secret".to_string()));
        request
    }

    fn post(target: &str, token: Option<&str>, body: Value) -> Request {
        let bytes = crate::pyjson::to_compact(&body).into_bytes();
        let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        if let Some(token) = token {
            headers.push(("X-Zen-Mcp-Token".to_string(), token.to_string()));
        }
        Request {
            method: "POST".to_string(),
            target: target.to_string(),
            version: "HTTP/1.1".to_string(),
            headers,
            content_length: Some(bytes.len()),
            body: bytes,
        }
    }

    fn broker() -> Broker {
        Broker::new(Arc::new(BrokerState::new()), "secret")
    }

    #[test]
    fn constant_time_comparison() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn decodes_query_components() {
        assert_eq!(percent_decode("a+b%20c"), "a b c");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%2"), "%2");
        assert_eq!(percent_decode("%e2%98%95"), "☕");
        assert_eq!(
            query_param("client=zen%2Dbridge&x=1", "client").as_deref(),
            Some("zen-bridge")
        );
        assert_eq!(query_param("client=&x=1", "client"), None);
        assert_eq!(query_param("client", "client"), None);
        assert_eq!(query_param("x=1", "client"), None);
    }

    #[test]
    fn routes_like_the_legacy_server() {
        let broker = broker();
        assert_eq!(
            broker.handle(&request("OPTIONS", "/anything")),
            Reply::no_content()
        );
        assert_eq!(broker.handle(&request("GET", "/nope")), not_found());
        assert_eq!(broker.handle(&request("POST", "/health")), not_found());
        assert_eq!(broker.handle(&request("PUT", "/health")).status, 501);
    }

    #[test]
    fn health_is_public_and_ordered() {
        let broker = broker();
        let reply = broker.handle(&request("GET", "/health"));
        assert_eq!(reply.status, 200);
        let body = reply.body.unwrap();
        assert_eq!(
            crate::pyjson::to_compact(&body),
            r#"{"ok":true,"queued":0,"bridge":null,"bridge_age":null}"#
        );
    }

    #[test]
    fn privileged_routes_require_the_token() {
        let broker = broker();
        assert_eq!(broker.handle(&request("GET", "/poll")).status, 401);
        assert_eq!(
            broker.handle(&post("/command", None, json!({}))).status,
            401
        );
        assert_eq!(
            broker
                .handle(&post("/result", Some("wrong"), json!({})))
                .status,
            401
        );
        assert_eq!(
            broker.handle(&request("GET", "/poll")).body,
            Some(json!({"error": "unauthorized"}))
        );
    }

    #[test]
    fn command_validates_its_body() {
        let broker = broker();
        assert_eq!(
            broker
                .handle(&post("/command", Some("secret"), json!({})))
                .body,
            Some(json!({"error": "command is required"}))
        );
        assert_eq!(
            broker
                .handle(&post("/command", Some("secret"), json!({"command": ""})))
                .body,
            Some(json!({"error": "command is required"}))
        );
        assert_eq!(
            broker
                .handle(&post("/command", Some("secret"), json!({"command": 5})))
                .body,
            Some(json!({"error": "command is required"}))
        );
        assert_eq!(
            broker
                .handle(&post(
                    "/command",
                    Some("secret"),
                    json!({"command": "x", "params": []})
                ))
                .body,
            Some(json!({"error": "params must be an object"}))
        );
        assert_eq!(
            broker
                .handle(&post(
                    "/command",
                    Some("secret"),
                    json!({"command": "x", "timeout": "soon"})
                ))
                .body,
            Some(json!({"error": "timeout must be a number"}))
        );
        assert_eq!(
            broker
                .handle(&post(
                    "/command",
                    Some("secret"),
                    json!({"command": "x", "timeout": null})
                ))
                .body,
            Some(json!({"error": "timeout must be a number"}))
        );
    }

    #[test]
    fn command_rejects_empty_and_oversized_bodies() {
        let broker = broker();
        let mut empty = post("/command", Some("secret"), json!({}));
        empty.body.clear();
        empty.content_length = Some(0);
        assert_eq!(
            broker.handle(&empty).body,
            Some(json!({"error": "invalid body size"}))
        );
        empty.content_length = Some(9 * 1024 * 1024);
        assert_eq!(
            broker.handle(&empty).body,
            Some(json!({"error": "invalid body size"}))
        );
    }

    #[test]
    fn command_rejects_non_object_and_malformed_json() {
        let broker = broker();
        assert_eq!(
            broker
                .handle(&post("/command", Some("secret"), json!([1])))
                .body,
            Some(json!({"error": "body must be a JSON object"}))
        );
        let mut broken = post("/command", Some("secret"), json!({"command": "x"}));
        broken.body = b"{oops".to_vec();
        broken.content_length = Some(5);
        let reply = broker.handle(&broken);
        assert_eq!(reply.status, 400);
        assert!(reply.body.unwrap()["error"]
            .as_str()
            .unwrap()
            .starts_with("JSON decode error: "));
    }

    #[test]
    fn result_requires_a_command_id() {
        let broker = broker();
        assert_eq!(
            broker.handle(&post("/result", Some("secret"), json!({"id": 5}))),
            Reply::json(404, json!({"error": "unknown command id"}))
        );
        assert_eq!(
            broker.handle(&post("/result", Some("secret"), json!({"id": "nope"}))),
            Reply::json(404, json!({"error": "unknown command id"}))
        );
    }

    #[test]
    fn full_command_round_trip_over_the_router() {
        let broker = Arc::new(broker());
        let waiter = broker.clone();
        let handle = std::thread::spawn(move || {
            waiter.handle(&post(
                "/command",
                Some("secret"),
                json!({"command": "list_tabs", "params": {"workspace": "Work"}, "timeout": 5}),
            ))
        });
        // Wait until the command is queued, then act as the bridge.
        let mut claimed = Vec::new();
        for _ in 0..500 {
            let reply = broker.handle(&authorized_get("/poll?client=test-bridge"));
            claimed = reply.body.unwrap()["commands"].as_array().unwrap().clone();
            if !claimed.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0]["command"], "list_tabs");
        let id = claimed[0]["id"].as_str().unwrap().to_string();
        let ack = broker.handle(&post(
            "/result",
            Some("secret"),
            json!({"id": id, "ok": true, "result": {"tabs": 3}}),
        ));
        assert_eq!(ack, Reply::json(200, json!({"ok": true})));
        let reply = handle.join().unwrap();
        assert_eq!(reply.status, 200);
        let body = reply.body.unwrap();
        assert_eq!(body["id"], id);
        assert_eq!(body["ok"], true);
        assert_eq!(body["bridge"], "test-bridge");
        assert_eq!(body["result"], json!({"tabs": 3}));
    }

    #[test]
    fn bridge_failure_is_a_500_with_the_error_text() {
        let broker = Arc::new(broker());
        let waiter = broker.clone();
        let handle = std::thread::spawn(move || {
            waiter.handle(&post(
                "/command",
                Some("secret"),
                json!({"command": "activate_workspace", "timeout": 5}),
            ))
        });
        let mut id = String::new();
        for _ in 0..500 {
            let reply = broker.handle(&authorized_get("/poll"));
            let claimed = reply.body.unwrap()["commands"].as_array().unwrap().clone();
            if !claimed.is_empty() {
                id = claimed[0]["id"].as_str().unwrap().to_string();
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        broker.handle(&post(
            "/result",
            Some("secret"),
            json!({"id": id, "ok": false, "error": "Error: workspace not found"}),
        ));
        let reply = handle.join().unwrap();
        assert_eq!(reply.status, 500);
        let body = reply.body.unwrap();
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"], "Error: workspace not found");
    }

    #[test]
    fn command_times_out_quickly_when_no_bridge_polls() {
        let broker = broker();
        let started = std::time::Instant::now();
        let reply = broker.handle(&post(
            "/command",
            Some("secret"),
            json!({"command": "introspect", "timeout": 0.05}),
        ));
        assert_eq!(reply.status, 504);
        let body = reply.body.unwrap();
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"], TIMEOUT_MESSAGE);
        // timeout clamped to a 1s minimum, like the legacy broker
        assert!(started.elapsed() >= Duration::from_millis(900));
    }

    #[test]
    fn reply_bodies_and_tokens() {
        assert_eq!(Reply::no_content().body_bytes(), Vec::<u8>::new());
        assert_eq!(
            Reply::json(200, json!({"a": 1})).body_bytes(),
            br#"{"a":1}"#.to_vec()
        );
    }

    #[test]
    fn result_rejects_a_malformed_body() {
        let broker = broker();
        let mut request = post("/result", Some("secret"), json!({"id": "x"}));
        request.body = b"[]".to_vec();
        request.content_length = Some(2);
        assert_eq!(
            broker.handle(&request).body,
            Some(json!({"error": "body must be a JSON object"}))
        );
    }

    #[test]
    fn truthy_ok_values_complete_the_command() {
        let broker = broker();
        let values = [
            json!("s"),
            json!([1]),
            json!({"a": 1}),
            json!(true),
            json!(2),
        ];
        for (index, value) in values.into_iter().enumerate() {
            let id = format!("id{index}");
            broker.state().submit(id.clone(), "x".into(), Map::new());
            let reply = broker.handle(&post(
                "/result",
                Some("secret"),
                json!({"id": id, "ok": value, "result": 1}),
            ));
            assert_eq!(reply.status, 200);
            assert_eq!(
                broker.state().wait(&id, Duration::from_millis(1)),
                Outcome::Completed {
                    result: Some(json!(1)),
                    error: None,
                    client: None
                }
            );
        }
    }

    #[test]
    fn timeout_parsing_matches_python_float() {
        assert_eq!(parse_timeout(None), Some(30.0));
        assert_eq!(parse_timeout(Some(&json!(2.5))), Some(2.5));
        assert_eq!(parse_timeout(Some(&json!("7"))), Some(7.0));
        assert_eq!(parse_timeout(Some(&json!(true))), Some(1.0));
        assert_eq!(parse_timeout(Some(&json!(false))), Some(0.0));
        assert_eq!(parse_timeout(Some(&json!({}))), None);
        assert_eq!(parse_timeout(Some(&json!("nan"))), None);
    }

    #[test]
    fn result_accepts_falsy_ok_values_like_python() {
        let broker = broker();
        let state = broker.state().clone();
        state.submit("id1".into(), "x".into(), Map::new());
        let reply = broker.handle(&post(
            "/result",
            Some("secret"),
            json!({"id": "id1", "ok": 0, "error": "nope"}),
        ));
        assert_eq!(reply.status, 200);
        assert_eq!(
            state.wait("id1", Duration::from_millis(1)),
            Outcome::Completed {
                result: None,
                error: Some("nope".into()),
                client: None
            }
        );
    }

    #[test]
    fn result_renders_non_string_errors_as_json() {
        let broker = broker();
        let state = broker.state().clone();
        state.submit("id2".into(), "x".into(), Map::new());
        let reply = broker.handle(&post(
            "/result",
            Some("secret"),
            json!({"id": "id2", "ok": false, "error": {"detail": "boom"}}),
        ));
        assert_eq!(reply.status, 200);
        assert_eq!(
            state.wait("id2", Duration::from_millis(1)),
            Outcome::Completed {
                result: None,
                error: Some(r#"{"detail":"boom"}"#.into()),
                client: None
            }
        );
    }

    #[test]
    fn percent_decoding_handles_invalid_utf8_bytes() {
        assert_eq!(percent_decode("%ff"), "\u{fffd}");
        assert_eq!(percent_decode("%e2%98%95"), "☕");
    }
}
