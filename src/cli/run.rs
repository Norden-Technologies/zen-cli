//! Execution of a parsed invocation.
//!
//! The broker client is synchronous; output and exit codes mirror the legacy
//! MCP server's tool result semantics (`isError` becomes exit code 1).

use crate::broker_client::BrokerClient;
use crate::cli::Invocation;
use crate::pyjson;
use serde_json::Value;
use std::io::Write;

/// Render a broker value the way the legacy `tool_result()` did: strings pass
/// through unchanged, everything else is `json.dumps(value, indent=2)`.
///
/// ```
/// use serde_json::json;
/// use zen_mcp::cli::render_tool_value;
/// assert_eq!(render_tool_value(&json!("plain")), "plain");
/// assert_eq!(render_tool_value(&json!({"a": 1})), "{\n  \"a\": 1\n}");
/// ```
pub fn render_tool_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => pyjson::to_pretty(other),
    }
}

/// Execute `invocation`, writing output/errors and returning the exit code.
///
/// In `--json` mode stdout is exactly the legacy tool result text and the exit
/// code is `0`/`1`. In human mode successful text goes to stdout and failures
/// are prefixed on stderr.
pub fn execute(invocation: Invocation, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let client = BrokerClient::new(invocation.broker, invocation.token);
    let (ok, value) = client.call(
        invocation.spec.name,
        Value::Object(invocation.arguments),
        invocation.timeout,
    );
    let text = render_tool_value(&value);
    if invocation.json {
        let _ = writeln!(out, "{text}");
        return if ok { 0 } else { 1 };
    }
    if ok {
        let _ = writeln!(out, "{text}");
        0
    } else {
        let _ = writeln!(err, "error: {text}");
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{parse_with, Env};
    use std::net::TcpListener;

    /// One-connection mock broker answering with `status` and `body`.
    fn mock_broker(status: u16, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 8192];
            let _ = std::io::Read::read(&mut stream, &mut buffer);
            let response = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = std::io::Write::write_all(&mut stream, response.as_bytes());
        });
        format!("http://{addr}")
    }

    fn invocation(broker: String, json_mode: bool) -> Invocation {
        let mut args = vec!["introspect".to_string(), "--broker".to_string(), broker];
        if json_mode {
            args.push("--json".to_string());
        }
        parse_with(&args, &Env::default())
            .unwrap()
            .invocation()
            .expect("expected a run outcome")
    }

    #[test]
    fn json_mode_prints_the_exact_tool_text_on_success() {
        let broker = mock_broker(200, r#"{"ok":true,"result":{"tabs":2}}"#);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = execute(invocation(broker, true), &mut out, &mut err);
        assert_eq!(code, 0);
        assert_eq!(String::from_utf8(out).unwrap(), "{\n  \"tabs\": 2\n}\n");
        assert!(err.is_empty());
    }

    #[test]
    fn json_mode_prints_the_exact_error_text_and_exits_1() {
        let broker = mock_broker(500, r#"{"ok":false,"error":"Error: workspace not found"}"#);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = execute(invocation(broker, true), &mut out, &mut err);
        assert_eq!(code, 1);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "Error: workspace not found\n"
        );
        assert!(err.is_empty());
    }

    #[test]
    fn human_mode_writes_success_to_stdout() {
        let broker = mock_broker(200, r#"{"ok":true,"result":"plain text"}"#);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = execute(invocation(broker, false), &mut out, &mut err);
        assert_eq!(code, 0);
        assert_eq!(String::from_utf8(out).unwrap(), "plain text\n");
        assert!(err.is_empty());
    }

    #[test]
    fn human_mode_writes_errors_to_stderr() {
        let broker = mock_broker(500, r#"{"ok":false,"error":"boom"}"#);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = execute(invocation(broker, false), &mut out, &mut err);
        assert_eq!(code, 1);
        assert!(out.is_empty());
        assert_eq!(String::from_utf8(err).unwrap(), "error: boom\n");
    }
}
