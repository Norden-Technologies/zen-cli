//! End-to-end tests of the `zen-cli` CLI binary.
//!
//! Each test spawns the real binary against a one-connection mock broker on
//! localhost and checks stdout/stderr bytes and exit codes. No Zen browser and
//! no external service is involved.

use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Output};

/// One-connection mock broker answering with `status` and `body`.
fn mock_broker(status: u16, body: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buffer = [0u8; 8192];
        let _ = stream.read(&mut buffer);
        let response = format!(
            "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
    });
    format!("http://{addr}")
}

/// One-connection mock broker that echoes the request JSON as the tool result.
fn mock_broker_echo() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut length = 0usize;
        loop {
            line.clear();
            reader.read_line(&mut line).unwrap();
            if let Some(value) = line.strip_prefix("Content-Length: ") {
                length = value.trim().parse().unwrap();
            }
            if line == "\r\n" {
                break;
            }
        }
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).unwrap();
        let request: Value = serde_json::from_slice(&body).unwrap();
        let payload = serde_json::json!({"ok": true, "result": request}).to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        let _ = stream.write_all(response.as_bytes());
    });
    format!("http://{addr}")
}

fn run(args: &[&str], broker: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zen-cli"));
    command.args(args);
    match broker {
        Some(url) => {
            command.env("ZEN_CLI_BROKER", url);
        }
        None => {
            command
                .env_remove("ZEN_CLI_BROKER")
                .env_remove("ZEN_CLI_TOKEN");
        }
    }
    command.output().unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

#[test]
fn json_mode_reproduces_the_legacy_tool_text_exactly() {
    let broker = mock_broker(200, r#"{"ok":true,"result":{"a":"é","b":[1,false]}}"#);
    let output = run(&["--json", "introspect"], Some(&broker));
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout(&output),
        "{\n  \"a\": \"\\u00e9\",\n  \"b\": [\n    1,\n    false\n  ]\n}\n"
    );
    assert!(stderr(&output).is_empty());
}

#[test]
fn human_mode_prints_readable_output() {
    let broker = mock_broker(200, r#"{"ok":true,"result":"plain text"}"#);
    let output = run(&["introspect"], Some(&broker));
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), "plain text\n");
}

#[test]
fn json_mode_prints_bridge_errors_and_exits_1() {
    let broker = mock_broker(
        500,
        r#"{"ok":false,"error":"Error: workspace not found: missing"}"#,
    );
    let output = run(
        &["--json", "activate-workspace", "--workspace", "missing"],
        Some(&broker),
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "Error: workspace not found: missing\n");
    assert!(stderr(&output).is_empty());
}

#[test]
fn human_mode_reports_errors_on_stderr() {
    let broker = mock_broker(500, r#"{"ok":false,"error":"boom"}"#);
    let output = run(&["introspect"], Some(&broker));
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout(&output).is_empty());
    assert_eq!(stderr(&output), "error: boom\n");
}

#[test]
fn typed_flags_reach_the_broker_unchanged() {
    let broker = mock_broker_echo();
    let output = run(
        &[
            "--json",
            "list-tabs",
            "--workspace",
            "Work",
            "--include-hidden=false",
        ],
        Some(&broker),
    );
    assert_eq!(output.status.code(), Some(0));
    let text = stdout(&output);
    assert!(text.contains("\"command\": \"list_tabs\""), "{text}");
    assert!(text.contains("\"workspace\": \"Work\""), "{text}");
    assert!(text.contains("\"includeHidden\": false"), "{text}");
    assert!(text.contains("\"timeout\": 45"), "{text}");
}

#[test]
fn raw_params_reach_the_broker_unchanged() {
    let broker = mock_broker_echo();
    let output = run(
        &[
            "--json",
            "move-tabs",
            "--params",
            r#"{"tab_ids":["t1"],"workspace":"Work"}"#,
        ],
        Some(&broker),
    );
    assert_eq!(output.status.code(), Some(0));
    let text = stdout(&output);
    assert!(text.contains("\"command\": \"move_tabs\""), "{text}");
    assert!(
        text.contains("\"tab_ids\": [\n      \"t1\"\n    ]"),
        "{text}"
    );
}

#[test]
fn help_is_complete() {
    let output = run(&["--help"], None);
    assert_eq!(output.status.code(), Some(0));
    let text = stdout(&output);
    for command in [
        "introspect",
        "get-active-workspace",
        "list-workspaces",
        "list-tabs",
        "get-workspace-tabs",
        "close-duplicate-tabs",
        "move-tabs",
        "activate-workspace",
        "open-tab",
        "close-tab",
    ] {
        assert!(text.contains(command), "missing {command}");
    }
    assert!(text.contains("--json"));

    let output = run(&["open-tab", "--help"], None);
    assert_eq!(output.status.code(), Some(0));
    let text = stdout(&output);
    assert!(text.contains("--url <STRING>"));
    assert!(text.contains("--container-id <INTEGER>"));
    assert!(text.contains("--in-background <BOOLEAN> (default: false)"));
}

#[test]
fn usage_errors_exit_2() {
    for args in [
        vec!["nope"],
        vec!["list-tabs", "--nope"],
        vec!["list-tabs", "--timeout", "soon"],
        vec!["--json=maybe", "list-tabs"],
    ] {
        let output = run(&args, None);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(stderr(&output).contains("zen-cli:"), "{args:?}");
        assert!(stdout(&output).is_empty(), "{args:?}");
    }
}

#[test]
fn environment_token_is_accepted() {
    // The mock broker does not inspect the token, but the CLI must start with
    // both env vars present and produce a result.
    let broker = mock_broker(200, r#"{"ok":true,"result":"ok-from-env"}"#);
    let mut command = Command::new(env!("CARGO_BIN_EXE_zen-cli"));
    command
        .args(["--json", "introspect"])
        .env("ZEN_CLI_BROKER", &broker)
        .env("ZEN_CLI_TOKEN", "env-token");
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), "ok-from-env\n");
}
