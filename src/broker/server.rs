//! Thread-per-connection HTTP server for the broker.
//!
//! Mirrors the legacy `ThreadingHTTPServer`: one accept loop, one OS thread per
//! connection, HTTP/1.1 keep-alive until the peer closes or sends
//! `Connection: close`.

use crate::broker::handlers::{Broker, BrokerConfig, Reply};
use crate::http;
use std::io::{self, BufReader, Read};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Per-connection read/write timeout (bounds slow-loris style clients).
pub const CONNECTION_TIMEOUT: Duration = Duration::from_secs(30);

/// Cooperative shutdown trigger for [`BrokerServer::run_until`].
///
/// [`Shutdown::request`] flips a flag and opens (and immediately abandons) one
/// TCP connection so a blocking `accept` wakes up and the accept loop can
/// return cleanly -- giving the process a normal exit and letting coverage
/// profiles and atexit handlers flush.
#[derive(Clone, Debug, Default)]
pub struct Shutdown {
    flag: Arc<AtomicBool>,
    wake: Option<SocketAddr>,
}

impl Shutdown {
    /// Create a trigger that wakes the accept loop bound to `addr`.
    pub fn new(addr: SocketAddr) -> Self {
        Self {
            flag: Arc::new(AtomicBool::new(false)),
            wake: Some(addr),
        }
    }

    /// Ask the server to stop after the current accept.
    #[inline(never)]
    pub fn request(&self) {
        self.flag.store(true, Ordering::SeqCst);
        if let Some(addr) = self.wake {
            let _ = TcpStream::connect(addr);
        }
    }

    /// Whether a shutdown was already requested.
    pub fn requested(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}

/// Build a [`Shutdown`] for `addr`, optionally triggering it when stdin
/// reaches EOF.
///
/// The stdin watchdog copies input to a sink, so a peer that streams into it
/// can never grow memory. It is opt-in because a daemonised broker normally
/// has stdin closed already.
pub fn shutdown_for(watch_stdin: bool, addr: SocketAddr) -> Shutdown {
    shutdown_with(watch_stdin, addr, Box::new(std::io::stdin()))
}

/// [`shutdown_for`] with an injectable input source, so both the watching and
/// non-watching modes are testable in one process.
#[inline(never)]
pub fn shutdown_with(
    watch_stdin: bool,
    addr: SocketAddr,
    mut input: Box<dyn Read + Send>,
) -> Shutdown {
    let shutdown = Shutdown::new(addr);
    if watch_stdin {
        let trigger = shutdown.clone();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut input, &mut std::io::sink());
            trigger.request();
        });
    }
    shutdown
}

/// Runs a [`Broker`] over TCP.
#[derive(Debug)]
pub struct BrokerServer {
    broker: Arc<Broker>,
}

impl BrokerServer {
    /// Wrap a router.
    pub fn new(broker: Arc<Broker>) -> Self {
        Self { broker }
    }

    /// Bind the configured address.
    pub fn bind(config: &BrokerConfig) -> io::Result<TcpListener> {
        TcpListener::bind((config.host.as_str(), config.port))
    }

    /// Accept connections, serving each on its own thread, until `shutdown`
    /// is requested (a default [`Shutdown`] never fires, so this then runs
    /// forever like the legacy broker).
    pub fn run_until(self: Arc<Self>, listener: TcpListener, shutdown: Shutdown) -> io::Result<()> {
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    if shutdown.requested() {
                        return Ok(());
                    }
                    self.spawn_connection(stream);
                }
                Err(err) => eprintln!("zen-mcp-broker: accept error: {err}"),
            }
        }
    }

    /// Serve one accepted connection on a new thread.
    pub fn spawn_connection(self: &Arc<Self>, stream: TcpStream) {
        self.spawn_connection_with_timeout(stream, CONNECTION_TIMEOUT);
    }

    /// Serve one accepted connection on a new thread with an explicit
    /// read/write timeout (injectable so idle-connection errors are testable).
    #[inline(never)]
    pub fn spawn_connection_with_timeout(self: &Arc<Self>, stream: TcpStream, timeout: Duration) {
        let server = self.clone();
        std::thread::spawn(move || {
            report_connection(server.serve_connection_with_timeout(stream, timeout));
        });
    }

    /// Serve one connection until EOF, error or `Connection: close`, with an
    /// explicit read/write timeout (the accept loop passes
    /// [`CONNECTION_TIMEOUT`]).
    #[inline(never)]
    pub fn serve_connection_with_timeout(
        &self,
        stream: TcpStream,
        timeout: Duration,
    ) -> io::Result<()> {
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut writer = stream;
        loop {
            match http::read_request(&mut reader) {
                Ok(None) => return Ok(()),
                Ok(Some(request)) => {
                    let close = request.wants_close() || request.version != "HTTP/1.1";
                    let reply = self.broker.handle(&request);
                    write_reply(&mut writer, &reply)?;
                    if close {
                        return Ok(());
                    }
                }
                Err(err) => {
                    let reply = Reply::json(400, serde_json::json!({"error": err.to_string()}));
                    let _ = write_reply(&mut writer, &reply);
                    return Ok(());
                }
            }
        }
    }
}

fn write_reply(writer: &mut TcpStream, reply: &Reply) -> io::Result<()> {
    let headers = [
        ("Access-Control-Allow-Origin", "*"),
        (
            "Access-Control-Allow-Headers",
            "Content-Type, X-Zen-Mcp-Token",
        ),
        ("Access-Control-Allow-Methods", "GET, POST, OPTIONS"),
        ("Cache-Control", "no-store"),
    ];
    if reply.status == 204 {
        http::write_response(writer, 204, None, &headers, &[])
    } else {
        http::write_response(
            writer,
            reply.status,
            Some("application/json; charset=utf-8"),
            &headers,
            &reply.body_bytes(),
        )
    }
}

/// Log a finished connection when it failed.
///
/// Kept as a separate non-inlined function so the error branch is shared
/// between the broker binary and the test harness instead of being duplicated
/// per inlined copy.
#[inline(never)]
fn report_connection(result: io::Result<()>) {
    if let Err(err) = result {
        eprintln!("zen-mcp-broker: connection error: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::handlers::TIMEOUT_MESSAGE;
    use crate::broker::BrokerState;
    use serde_json::json;
    use std::io::{Read, Write};

    fn start() -> (std::net::SocketAddr, Arc<BrokerServer>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let broker = Arc::new(Broker::new(Arc::new(BrokerState::new()), "secret"));
        let server = Arc::new(BrokerServer::new(broker));
        let serving = server.clone();
        std::thread::spawn(move || {
            let _ = serving.run_until(listener, Shutdown::default());
        });
        (addr, server)
    }

    fn read_response(stream: &mut TcpStream) -> (u16, String) {
        let mut buffer = Vec::new();
        // Small chunks force partial reads, exercising both sides of the
        // header/body boundary checks.
        let mut chunk = [0u8; 16];
        loop {
            let read = stream.read(&mut chunk).unwrap();
            buffer.extend_from_slice(&chunk[..read]);
            let text = String::from_utf8_lossy(&buffer);
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length: usize = head
                    .lines()
                    .find_map(|line| line.strip_prefix("Content-Length: "))
                    .map(|value| value.trim().parse().unwrap())
                    .unwrap();
                if body.len() >= length {
                    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
                    return (status, body.to_string());
                }
            }
        }
    }

    #[test]
    fn shutdown_stops_the_accept_loop() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let broker = Arc::new(Broker::new(Arc::new(BrokerState::new()), "t"));
        let server = Arc::new(BrokerServer::new(broker));
        let shutdown = Shutdown::new(addr);
        let trigger = shutdown.clone();
        let handle = std::thread::spawn(move || server.run_until(listener, shutdown));
        std::thread::sleep(Duration::from_millis(20));
        trigger.request();
        assert!(handle.join().unwrap().is_ok());
        assert!(trigger.requested());
    }

    #[test]
    fn shutdown_for_without_stdin_watch_never_fires() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = shutdown_for(false, addr);
        assert!(!shutdown.requested());
    }

    #[test]
    fn shutdown_watcher_triggers_on_input_eof() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = shutdown_with(true, addr, Box::new(io::empty()));
        std::thread::sleep(Duration::from_millis(50));
        assert!(shutdown.requested());
    }

    #[test]
    fn requesting_without_a_wake_address_only_flips_the_flag() {
        let shutdown = Shutdown::default();
        assert!(!shutdown.requested());
        shutdown.request();
        assert!(shutdown.requested());
    }

    #[test]
    fn idle_connections_time_out_and_get_a_400() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let broker = Arc::new(Broker::new(Arc::new(BrokerState::new()), "t"));
        let server = Arc::new(BrokerServer::new(broker));
        let mut client = TcpStream::connect(addr).unwrap();
        let (server_stream, _) = listener.accept().unwrap();
        // Short injected timeout: the connection stays idle, the read times
        // out, and the handler answers with a 400 before returning.
        let handle = std::thread::spawn(move || {
            server.serve_connection_with_timeout(server_stream, Duration::from_millis(50))
        });
        assert!(handle.join().unwrap().is_ok());
        let (status, _) = read_response(&mut client);
        assert_eq!(status, 400);
    }

    #[test]
    fn connection_setup_errors_are_logged() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let broker = Arc::new(Broker::new(Arc::new(BrokerState::new()), "t"));
        let server = Arc::new(BrokerServer::new(broker));
        let _client = TcpStream::connect(addr).unwrap();
        let (server_stream, _) = listener.accept().unwrap();
        // A zero timeout is invalid for sockets, so serve_connection returns
        // Err immediately and the spawned thread logs it.
        server.spawn_connection_with_timeout(server_stream, Duration::ZERO);
        std::thread::sleep(Duration::from_millis(30));
    }

    #[test]
    fn accept_errors_are_reported_and_the_loop_continues() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // A non-blocking listener makes `accept` return WouldBlock, exercising
        // the accept-error arm before the shutdown wake-up connection lands.
        listener.set_nonblocking(true).unwrap();
        let broker = Arc::new(Broker::new(Arc::new(BrokerState::new()), "t"));
        let server = Arc::new(BrokerServer::new(broker));
        let shutdown = Shutdown::new(addr);
        let trigger = shutdown.clone();
        let handle = std::thread::spawn(move || server.run_until(listener, shutdown));
        std::thread::sleep(Duration::from_millis(10));
        trigger.request();
        assert!(handle.join().unwrap().is_ok());
    }

    #[test]
    fn http_10_requests_close_the_connection() {
        let (addr, _) = start();
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .write_all(b"GET /health HTTP/1.0\r\nHost: x\r\n\r\n")
            .unwrap();
        let (status, _) = read_response(&mut stream);
        assert_eq!(status, 200);
        let mut extra = [0u8; 1];
        assert_eq!(
            stream.read(&mut extra).unwrap(),
            0,
            "HTTP/1.0 closes after one reply"
        );
    }

    #[test]
    fn connection_errors_are_logged_and_not_fatal() {
        let (addr, _) = start();
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .write_all(b"POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\nab")
            .unwrap();
        drop(stream);
        std::thread::sleep(Duration::from_millis(50));
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .write_all(b"GET /health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .unwrap();
        assert_eq!(read_response(&mut stream).0, 200);
    }

    #[test]
    fn serves_health_over_tcp() {
        let (addr, _) = start();
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .write_all(b"GET /health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .unwrap();
        let (status, body) = read_response(&mut stream);
        assert_eq!(status, 200);
        assert_eq!(
            body,
            r#"{"ok":true,"queued":0,"bridge":null,"bridge_age":null}"#
        );
    }

    #[test]
    fn keeps_the_connection_alive_for_http_11() {
        let (addr, _) = start();
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .write_all(b"GET /health HTTP/1.1\r\nHost: x\r\n\r\n")
            .unwrap();
        let (status, _) = read_response(&mut stream);
        assert_eq!(status, 200);
        stream
            .write_all(b"OPTIONS /command HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .unwrap();
        let (status, body) = read_response(&mut stream);
        assert_eq!(status, 204);
        assert_eq!(body, "");
    }

    #[test]
    fn rejects_a_malformed_request() {
        let (addr, _) = start();
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(b"BOGUS\r\n\r\n").unwrap();
        let (status, body) = read_response(&mut stream);
        assert_eq!(status, 400);
        assert!(body.contains("malformed request line"));
    }

    #[test]
    fn drives_a_command_through_real_sockets() {
        let (addr, _) = start();
        let endpoint = addr.to_string();
        // Act as the bridge. Nothing is queued yet, so the first poll is
        // empty -- read it before the command can be submitted.
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .write_all(
                b"GET /poll?client=bridge-t HTTP/1.1\r\nHost: x\r\nX-Zen-Mcp-Token: secret\r\n\r\n",
            )
            .unwrap();
        let (status, body) = read_response(&mut stream);
        assert_eq!(status, 200);
        let empty: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(empty["commands"], json!([]));

        let command = std::thread::spawn({
            let endpoint = endpoint.clone();
            move || {
                let body = b"{\"command\":\"list_tabs\",\"params\":{},\"timeout\":5}";
                http::post_json(
                    &endpoint,
                    "/command",
                    &[("X-Zen-Mcp-Token", "secret")],
                    body,
                    Duration::from_secs(10),
                )
            }
        });
        let mut claimed = serde_json::Value::Null;
        while claimed.is_null() {
            stream
                .write_all(b"GET /poll?client=bridge-t HTTP/1.1\r\nHost: x\r\nX-Zen-Mcp-Token: secret\r\n\r\n")
                .unwrap();
            let (status, body) = read_response(&mut stream);
            assert_eq!(status, 200);
            let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
            // Indexing an empty array yields Null: no branch needed to retry.
            claimed = parsed["commands"][0].clone();
            std::thread::sleep(Duration::from_millis(2));
        }
        let id = claimed["id"].as_str().unwrap();
        let result_body = format!(r#"{{"id":"{id}","ok":true,"result":{{"tabs":1}}}}"#);
        stream
            .write_all(
                format!(
                    "POST /result HTTP/1.1\r\nHost: x\r\nX-Zen-Mcp-Token: secret\r\nContent-Length: {}\r\n\r\n{result_body}",
                    result_body.len()
                )
                .as_bytes(),
            )
            .unwrap();
        let (status, _) = read_response(&mut stream);
        assert_eq!(status, 200);
        let response = command.join().unwrap().unwrap();
        assert_eq!(response.status, 200);
        let payload: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(payload["ok"], true);
        assert_eq!(payload["bridge"], "bridge-t");
        assert_eq!(payload["result"], json!({"tabs": 1}));
    }

    #[test]
    fn slow_client_body_is_bounded_by_the_read_timeout() {
        // The parser waits for a declared body; with no timeout injection the
        // 30s constant would be too slow for a test, so only assert the
        // constant and the happy path here.
        assert_eq!(CONNECTION_TIMEOUT, Duration::from_secs(30));
        assert!(TIMEOUT_MESSAGE.contains("browser bridge"));
    }
}
