//! End-to-end test of the `zen-mcp-broker` binary over real sockets.
//!
//! Spawns the actual binary, drives the same HTTP contract the MCP server and
//! the browser bridge use, and checks a full command round trip. Everything is
//! local: no Zen browser and no external service is contacted.

use serde_json::Value;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "it-token";

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

struct BrokerGuard(Child);

impl Drop for BrokerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_broker(port: u16) -> BrokerGuard {
    let child = Command::new(env!("CARGO_BIN_EXE_zen-mcp-broker"))
        .env("ZEN_MCP_HOST", "127.0.0.1")
        .env("ZEN_MCP_PORT", port.to_string())
        .env("ZEN_MCP_TOKEN", TOKEN)
        .env("ZEN_MCP_SHUTDOWN_ON_STDIN_EOF", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("broker binary starts");
    BrokerGuard(child)
}

fn wait_health(port: u16) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let _ =
                stream.write_all(b"GET /health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
            let mut raw = String::new();
            if stream.read_to_string(&mut raw).is_ok() && raw.starts_with("HTTP/1.1 200") {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("broker did not become healthy on port {port}");
}

fn http(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&str>,
    token: Option<&str>,
) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n");
    if let Some(token) = token {
        head.push_str(&format!("X-Zen-Mcp-Token: {token}\r\n"));
    }
    if let Some(body) = body {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).unwrap();
    if let Some(body) = body {
        stream.write_all(body.as_bytes()).unwrap();
    }
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw.as_str(), ""));
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, body.to_string())
}

#[test]
fn broker_rejects_an_invalid_port() {
    let output = Command::new(env!("CARGO_BIN_EXE_zen-mcp-broker"))
        .env("ZEN_MCP_PORT", "not-a-port")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("invalid ZEN_MCP_PORT: not-a-port"),
        "{stderr}"
    );
}

#[test]
fn broker_binary_serves_the_full_contract() {
    let port = free_port();
    let mut guard = spawn_broker(port);
    wait_health(port);
    // Send data before the EOF so both sides of the stdin watchdog's read
    // loop are exercised when we later close the pipe.
    guard
        .0
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"ping\n")
        .unwrap();

    let (status, body) = http(port, "GET", "/health", None, None);
    assert_eq!(status, 200);
    let health: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["queued"], 0);

    let (status, _) = http(port, "GET", "/poll?client=x", None, None);
    assert_eq!(status, 401);

    let (status, body) = http(port, "GET", "/poll?client=it-bridge", None, Some(TOKEN));
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        serde_json::json!({"commands": []})
    );

    let (status, body) = http(port, "OPTIONS", "/command", None, None);
    assert_eq!(status, 204);
    assert_eq!(body, "", "204 must be bodyless");

    let command = std::thread::spawn(move || {
        http(
            port,
            "POST",
            "/command",
            Some(r#"{"command":"list_tabs","params":{"workspace":"Work"},"timeout":10}"#),
            Some(TOKEN),
        )
    });

    let mut claimed = Value::Null;
    for _ in 0..1000 {
        let (_, body) = http(port, "GET", "/poll?client=it-bridge", None, Some(TOKEN));
        let payload: Value = serde_json::from_str(&body).unwrap();
        if let Some(first) = payload["commands"]
            .as_array()
            .and_then(|commands| commands.first())
        {
            claimed = first.clone();
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let id = claimed["id"]
        .as_str()
        .expect("bridge received the command")
        .to_string();
    assert_eq!(claimed["command"], "list_tabs");
    assert_eq!(claimed["params"], serde_json::json!({"workspace": "Work"}));

    let result_body = format!(r#"{{"id":"{id}","ok":true,"result":{{"tabs":2}}}}"#);
    let (status, body) = http(port, "POST", "/result", Some(&result_body), Some(TOKEN));
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        serde_json::json!({"ok": true})
    );

    let (status, body) = command.join().unwrap();
    assert_eq!(status, 200);
    let payload: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(payload["id"], id);
    assert_eq!(payload["ok"], true);
    assert_eq!(payload["bridge"], "it-bridge");
    assert_eq!(payload["result"], serde_json::json!({"tabs": 2}));

    let (status, body) = http(
        port,
        "POST",
        "/result",
        Some(r#"{"id":"unknown","ok":true}"#),
        Some(TOKEN),
    );
    assert_eq!(status, 404);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        serde_json::json!({"error": "unknown command id"})
    );

    // Graceful shutdown: closing stdin must let the broker exit normally so
    // its coverage profile flushes (no SIGKILL).
    drop(guard.0.stdin.take());
    let status = guard.0.wait().unwrap();
    assert!(status.success(), "broker exited with {status}");
}
