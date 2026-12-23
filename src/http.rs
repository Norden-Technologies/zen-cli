//! Minimal HTTP/1.1 wire support shared by the broker client and the broker
//! server.
//!
//! The legacy stack used Python's `urllib` (client) and
//! `http.server.ThreadingHTTPServer` (server). Only the small subset those
//! peers actually speak is implemented here: request lines, headers,
//! `Content-Length` bodies and chunked response decoding, all over
//! `std::net::TcpStream` -- no external HTTP crate.
//!
//! ```
//! use zen_mcp::http::{Request, read_request};
//! let mut input = b"GET /health HTTP/1.1\r\nHost: x\r\n\r\n".as_slice();
//! let request = read_request(&mut input).unwrap().unwrap();
//! assert_eq!(request.method, "GET");
//! assert_eq!(request.path(), "/health");
//! ```

use std::io::{self, BufRead, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// Maximum accepted request body, mirroring the legacy broker's 8 MiB cap.
pub const MAX_BODY: usize = 8 * 1024 * 1024;

/// A parsed HTTP request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    /// Method verb, e.g. `GET`.
    pub method: String,
    /// Request target as sent, e.g. `/poll?client=x`.
    pub target: String,
    /// Protocol version, e.g. `HTTP/1.1`.
    pub version: String,
    /// Header fields in wire order (names keep their original case).
    pub headers: Vec<(String, String)>,
    /// Raw body bytes.
    pub body: Vec<u8>,
    /// Declared `Content-Length`, if the peer sent one.
    pub content_length: Option<usize>,
}

impl Request {
    /// Path portion of the request target (before `?`).
    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or("")
    }

    /// Query portion of the request target (after `?`), or `""`.
    pub fn query(&self) -> &str {
        self.target
            .split_once('?')
            .map(|(_, query)| query)
            .unwrap_or("")
    }

    /// Case-insensitive header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Whether the peer asked to close the connection after this exchange.
    pub fn wants_close(&self) -> bool {
        self.header("connection")
            .map(|value| value.eq_ignore_ascii_case("close"))
            .unwrap_or(false)
    }
}

/// Read one request from a buffered stream.
///
/// Returns `Ok(None)` on a clean EOF before the request line, and an
/// `InvalidData` error for a malformed request line, header or an oversized
/// body.
pub fn read_request(reader: &mut dyn BufRead) -> io::Result<Option<Request>> {
    let mut line = String::new();
    if read_line(reader, &mut line)? == 0 {
        return Ok(None);
    }
    let request_line = line.trim_end_matches(['\r', '\n']);
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(invalid("malformed request line"));
    };
    if parts.next().is_some() {
        return Err(invalid("malformed request line"));
    }
    let (method, target, version) = (method.to_string(), target.to_string(), version.to_string());

    let mut headers = Vec::new();
    loop {
        line.clear();
        if read_line(reader, &mut line)? == 0 {
            return Err(invalid("unexpected eof in headers"));
        }
        let header = line.trim_end_matches(['\r', '\n']);
        if header.is_empty() {
            break;
        }
        let Some((name, value)) = header.split_once(':') else {
            return Err(invalid("malformed header"));
        };
        headers.push((name.trim().to_string(), value.trim().to_string()));
    }

    let content_length = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map(|(_, value)| value.parse::<usize>())
        .transpose()
        .map_err(|_| invalid("invalid Content-Length"))?;
    if let Some(length) = content_length {
        if length > MAX_BODY {
            return Err(invalid("invalid body size"));
        }
    }
    let mut body = vec![0u8; content_length.unwrap_or(0)];
    reader.read_exact(&mut body)?;

    Ok(Some(Request {
        method,
        target,
        version,
        headers,
        body,
        content_length,
    }))
}

fn read_line(reader: &mut dyn BufRead, line: &mut String) -> io::Result<usize> {
    reader.read_line(line)
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

/// A response read from a server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Response {
    /// HTTP status code.
    pub status: u16,
    /// Decoded body bytes.
    pub body: Vec<u8>,
}

/// Issue a `POST` with a JSON body and read the full response.
///
/// `endpoint` is a `host:port` pair (the legacy broker URL's authority).
pub fn post_json(
    endpoint: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    timeout: Duration,
) -> io::Result<Response> {
    let stream = connect(endpoint, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;

    // Build the whole request in one buffer and write it once: one syscall,
    // no fd duplication and no intermediate Strings per header.
    let mut request = Vec::with_capacity(body.len() + 128);
    write!(
        &mut request,
        "POST {path} HTTP/1.1\r\nHost: {endpoint}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    )?;
    for (name, value) in headers {
        write!(&mut request, "{name}: {value}\r\n")?;
    }
    request.extend_from_slice(b"\r\n");
    request.extend_from_slice(body);
    (&stream).write_all(&request)?;

    let mut reader = io::BufReader::new(&stream);
    read_response(&mut reader)
}

fn connect(endpoint: &str, timeout: Duration) -> io::Result<TcpStream> {
    let addrs = endpoint.to_socket_addrs()?;
    let mut last = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => return Ok(stream),
            Err(err) => last = Some(err),
        }
    }
    Err(last
        .unwrap_or_else(|| io::Error::new(io::ErrorKind::AddrNotAvailable, "no address resolved")))
}

/// Read one response (status line, headers, body) from `reader`.
pub fn read_response(reader: &mut dyn BufRead) -> io::Result<Response> {
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Err(invalid("empty response"));
    }
    let status_line = line.trim_end_matches(['\r', '\n']);
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or("");
    let status = parts
        .next()
        .unwrap_or("")
        .parse::<u16>()
        .map_err(|_| invalid("bad status line"))?;
    if !version.starts_with("HTTP/") {
        return Err(invalid("bad status line"));
    }

    // Only the two headers that change body framing are kept: no per-header
    // String allocations.
    let mut chunked = false;
    let mut content_length = None;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let header = line.trim_end_matches(['\r', '\n']);
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            let (name, value) = (name.trim(), value.trim());
            if name.eq_ignore_ascii_case("transfer-encoding") {
                chunked = value.to_ascii_lowercase().contains("chunked");
            } else if name.eq_ignore_ascii_case("content-length") {
                content_length = value.parse::<usize>().ok();
            }
        }
    }

    let body = if chunked {
        read_chunked(reader)?
    } else if let Some(length) = content_length {
        if length > MAX_BODY {
            return Err(invalid("response body too large"));
        }
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body)?;
        body
    } else {
        let mut body = Vec::new();
        let mut limited = reader.take(MAX_BODY as u64 + 1);
        limited.read_to_end(&mut body)?;
        if body.len() > MAX_BODY {
            return Err(invalid("response body too large"));
        }
        body
    };
    Ok(Response { status, body })
}

fn read_chunked(reader: &mut dyn BufRead) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Err(invalid("eof in chunked body"));
        }
        let size_text = line.trim();
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or(""), 16)
            .map_err(|_| invalid("bad chunk size"))?;
        if size == 0 {
            // consume the trailer section
            loop {
                line.clear();
                if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
                    break;
                }
            }
            return Ok(body);
        }
        if size > MAX_BODY - body.len() {
            return Err(invalid("response body too large"));
        }
        let mut chunk = vec![0u8; size];
        reader.read_exact(&mut chunk)?;
        body.extend_from_slice(&chunk);
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf)?;
    }
}

/// Reason phrase for a status code, matching Python's `http.server` table for
/// the codes the broker emits.
pub fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        500 => "Internal Server Error",
        501 => "Unsupported method",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}

/// Write a complete HTTP/1.1 response.
pub fn write_response(
    writer: &mut dyn Write,
    status: u16,
    content_type: Option<&str>,
    headers: &[(&str, &str)],
    body: &[u8],
) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {status} {}\r\n", reason_phrase(status));
    if let Some(content_type) = content_type {
        head.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    writer.write_all(head.as_bytes())?;
    writer.write_all(body)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_request_with_body_and_query() {
        let raw = b"POST /result?x=1 HTTP/1.1\r\nHost: localhost\r\nX-Test: yes\r\nContent-Length: 7\r\n\r\n{\"a\":1}";
        let request = read_request(&mut raw.as_slice()).unwrap().unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.path(), "/result");
        assert_eq!(request.query(), "x=1");
        assert_eq!(request.header("x-test"), Some("yes"));
        assert_eq!(request.content_length, Some(7));
        assert_eq!(request.body, b"{\"a\":1}");
        assert!(!request.wants_close());
    }

    #[test]
    fn clean_eof_returns_none() {
        let mut empty: &[u8] = b"";
        assert!(read_request(&mut empty).unwrap().is_none());
    }

    #[test]
    fn rejects_malformed_input() {
        for mut raw in [
            b"garbage\r\n\r\n".as_slice(),
            b"GET / HTTP/1.1\r\nbroken header\r\n\r\n".as_slice(),
            b"POST / HTTP/1.1\r\nContent-Length: abc\r\n\r\n".as_slice(),
            b"POST / HTTP/1.1\r\nContent-Length: 999999999\r\n\r\n".as_slice(),
            b"GET / HTTP/1.1\r\n".as_slice(),
        ] {
            assert!(
                read_request(&mut raw).is_err(),
                "{raw:?} should be rejected"
            );
        }
    }

    #[test]
    fn reads_content_length_response() {
        let raw =
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 5\r\n\r\nhello";
        let response = read_response(&mut raw.as_slice()).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"hello");
    }

    #[test]
    fn ignores_an_invalid_content_length() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: abc\r\n\r\nbody";
        let response = read_response(&mut raw.as_slice()).unwrap();
        assert_eq!(response.body, b"body");
    }

    #[test]
    fn reads_chunked_response() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nwiki\r\n5\r\npedia\r\n0\r\n\r\n";
        let response = read_response(&mut raw.as_slice()).unwrap();
        assert_eq!(response.body, b"wikipedia");
    }

    #[test]
    fn reads_response_without_length_until_eof() {
        let raw = b"HTTP/1.1 200 OK\r\n\r\nall of it";
        let response = read_response(&mut raw.as_slice()).unwrap();
        assert_eq!(response.body, b"all of it");
    }

    #[test]
    fn rejects_oversized_responses() {
        // declared Content-Length beyond the cap
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 999999999\r\n\r\n";
        assert!(read_response(&mut raw.as_slice()).is_err());
        // a chunk size beyond the cap is rejected before allocating it
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n";
        assert!(read_response(&mut raw.as_slice()).is_err());
        // an endless body without Content-Length is capped at MAX_BODY + 1
        let mut endless = io::BufReader::new(
            io::Cursor::new(b"HTTP/1.1 200 OK\r\n\r\n".to_vec()).chain(io::repeat(b'x')),
        );
        assert!(read_response(&mut endless).is_err());
    }

    #[test]
    fn rejects_malformed_chunked_bodies() {
        // invalid chunk size
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n";
        assert!(read_response(&mut raw.as_slice()).is_err());
        // truncated chunk payload
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nab";
        assert!(read_response(&mut raw.as_slice()).is_err());
    }

    #[test]
    fn rejects_truncated_request_body() {
        let raw = b"POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\nabc";
        assert!(read_request(&mut raw.as_slice()).is_err());
    }

    #[test]
    fn ignores_malformed_response_headers() {
        let raw = b"HTTP/1.1 200 OK\r\nnot-a-header\r\nContent-Length: 2\r\n\r\nok";
        let response = read_response(&mut raw.as_slice()).unwrap();
        assert_eq!(response.body, b"ok");
    }

    #[test]
    fn consumes_chunked_trailers() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\nX-Trailer: yes\r\n\r\n";
        let response = read_response(&mut raw.as_slice()).unwrap();
        assert_eq!(response.body, b"hi");
    }

    #[test]
    fn rejects_truncated_response_body() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab";
        assert!(read_response(&mut raw.as_slice()).is_err());
    }

    #[test]
    fn rejects_eof_inside_chunked_body() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        assert!(read_response(&mut raw.as_slice()).is_err());
    }

    #[test]
    fn accepts_chunked_trailer_eof() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n";
        let response = read_response(&mut raw.as_slice()).unwrap();
        assert_eq!(response.body, b"");
    }

    #[test]
    fn rejects_extra_request_line_tokens() {
        let raw = b"GET / HTTP/1.1 extra\r\n\r\n";
        assert!(read_request(&mut raw.as_slice()).is_err());
    }

    #[test]
    fn reads_response_with_unterminated_headers() {
        let raw = b"HTTP/1.1 200 OK\r\nX: 1";
        let response = read_response(&mut raw.as_slice()).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"");
    }

    #[test]
    fn rejects_empty_response() {
        assert!(read_response(&mut b"".as_slice()).is_err());
    }

    #[test]
    fn rejects_non_http_version() {
        assert!(read_response(&mut b"FTP/1.1 200 OK\r\n\r\n".as_slice()).is_err());
    }

    #[test]
    fn rejects_bad_status_line() {
        assert!(read_response(&mut b"not-http\r\n\r\n".as_slice()).is_err());
        assert!(read_response(&mut b"HTTP/1.1 xx\r\n\r\n".as_slice()).is_err());
    }

    #[test]
    fn writes_a_complete_response() {
        let mut out = Vec::new();
        write_response(
            &mut out,
            404,
            Some("application/json"),
            &[("Cache-Control", "no-store")],
            b"{}",
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("HTTP/1.1 404 Not Found\r\n"));
        assert!(text.contains("Content-Length: 2\r\n"));
        assert!(text.contains("Cache-Control: no-store\r\n"));
        assert!(text.ends_with("\r\n\r\n{}"));
    }

    #[test]
    fn reason_phrases_match_python() {
        assert_eq!(reason_phrase(401), "Unauthorized");
        assert_eq!(reason_phrase(500), "Internal Server Error");
        assert_eq!(reason_phrase(504), "Gateway Timeout");
        assert_eq!(reason_phrase(501), "Unsupported method");
        assert_eq!(reason_phrase(999), "Unknown");
    }

    #[test]
    fn connection_close_is_detected() {
        let raw = b"GET / HTTP/1.1\r\nConnection: close\r\n\r\n";
        let request = read_request(&mut raw.as_slice()).unwrap().unwrap();
        assert!(request.wants_close());
    }

    struct FailingWriter;

    impl io::Write for FailingWriter {
        fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("injected failure"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("injected failure"))
        }
    }

    /// Writer whose writes succeed but whose flush fails.
    struct FlushFailingWriter;

    impl io::Write for FlushFailingWriter {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("injected flush failure"))
        }
    }

    #[test]
    fn invalid_utf8_is_propagated_from_every_read_line() {
        // request line and header reads
        assert!(read_request(&mut b"\xff\n".as_slice()).is_err());
        assert!(read_request(&mut b"GET / HTTP/1.1\r\n\xff\n".as_slice()).is_err());
        // status line, header, chunk size and trailer reads
        assert!(read_response(&mut b"\xff\n".as_slice()).is_err());
        assert!(read_response(&mut b"HTTP/1.1 200 OK\r\n\xff\n".as_slice()).is_err());
        assert!(read_response(
            &mut b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n\xff\n".as_slice()
        )
        .is_err());
        assert!(read_response(
            &mut b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\xff\n".as_slice()
        )
        .is_err());
    }

    #[test]
    fn writer_errors_are_propagated() {
        assert!(write_response(&mut FailingWriter, 200, None, &[], b"x").is_err());
        assert!(write_response(&mut FlushFailingWriter, 200, None, &[], b"x").is_err());
        // flush is unreachable through write_response when writes fail, so
        // exercise both writers' flush directly.
        assert!(FailingWriter.flush().is_err());
        assert!(FlushFailingWriter.flush().is_err());
    }
}
