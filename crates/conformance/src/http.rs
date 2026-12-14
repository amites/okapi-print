//! Minimal raw HTTP/1.1 client.
//!
//! A high-level client would merge duplicate headers and tidy the status line.
//! The point of this crate is to record exactly what the service sends, so the
//! request is written to the socket by hand and the response is parsed
//! byte-for-byte.

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use native_tls::TlsConnector;

const HEADER_TERMINATOR: &[u8] = b"\r\n\r\n";
const CRLF: &str = "\r\n";
const HTTP_VERSION: &str = "HTTP/1.1";
const HEADER_CONTENT_LENGTH: &str = "content-length";
const HEADER_TRANSFER_ENCODING: &str = "transfer-encoding";
const ENCODING_CHUNKED: &str = "chunked";
const METHOD_HEAD: &str = "HEAD";
const READ_BUFFER_BYTES: usize = 8192;
/// Responses with these statuses never have a body, whatever their headers say.
const STATUSES_WITHOUT_BODY: [u16; 2] = [204, 304];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    Http,
    Https,
}

#[derive(Debug, Clone)]
pub struct Target {
    pub scheme: Scheme,
    pub host: String,
    pub port: u16,
}

impl Target {
    /// Parses `http://host:port` or `https://host:port`.
    pub fn parse(url: &str) -> Result<Target, String> {
        let (scheme, rest) = if let Some(rest) = url.strip_prefix("http://") {
            (Scheme::Http, rest)
        } else if let Some(rest) = url.strip_prefix("https://") {
            (Scheme::Https, rest)
        } else {
            return Err(format!("unsupported URL scheme in {url}"));
        };
        let authority = rest.trim_end_matches('/');
        let (host, port) = authority
            .rsplit_once(':')
            .ok_or_else(|| format!("missing port in {url}"))?;
        let port = port
            .parse::<u16>()
            .map_err(|_| format!("invalid port in {url}"))?;
        Ok(Target {
            scheme,
            host: host.to_string(),
            port,
        })
    }

    pub fn authority(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

#[derive(Debug, Clone)]
pub struct RawRequest {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawResponse {
    /// Status line exactly as sent, without the line ending.
    pub status_line: String,
    pub status: u16,
    /// Headers in wire order, duplicates preserved.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub enum Outcome {
    Response(RawResponse),
    /// The service accepted the connection but sent nothing before the deadline.
    TimedOut,
}

/// Status line, status code and headers of a response.
pub type ResponseHead = (String, u16, Vec<(String, String)>);

trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

/// Counts response bytes, so a timeout with nothing received (the service is
/// holding the request) can be told apart from one that cut a response short.
struct Counting {
    inner: Box<dyn Stream>,
    received: usize,
}

impl Read for Counting {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buffer)?;
        self.received += read;
        Ok(read)
    }
}

impl Write for Counting {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.inner.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub fn send(target: &Target, request: &RawRequest, timeout: Duration) -> io::Result<Outcome> {
    let address = target
        .authority()
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "target did not resolve"))?;
    let tcp = TcpStream::connect_timeout(&address, timeout)?;
    tcp.set_read_timeout(Some(timeout))?;
    tcp.set_write_timeout(Some(timeout))?;

    let inner: Box<dyn Stream> = match target.scheme {
        Scheme::Http => Box::new(tcp),
        Scheme::Https => {
            // The service uses a certificate it generates for itself on each
            // install, so there is no chain to validate against.
            let connector = TlsConnector::builder()
                .danger_accept_invalid_certs(true)
                .danger_accept_invalid_hostnames(true)
                .build()
                .map_err(io::Error::other)?;
            let tls = connector
                .connect(&target.host, tcp)
                .map_err(|error| io::Error::other(error.to_string()))?;
            Box::new(tls)
        }
    };

    let mut stream = Counting { inner, received: 0 };
    stream.write_all(&encode_request(target, request))?;
    stream.flush()?;

    match read_response(&mut stream, request.method == METHOD_HEAD) {
        Ok(response) => Ok(Outcome::Response(response)),
        Err(error) if is_timeout(&error) && stream.received == 0 => Ok(Outcome::TimedOut),
        Err(error) if is_timeout(&error) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("timed out after {} bytes of an unfinished response", stream.received),
        )),
        Err(error) => Err(error),
    }
}

fn is_timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

pub fn encode_request(target: &Target, request: &RawRequest) -> Vec<u8> {
    let mut head = format!("{} {} {HTTP_VERSION}{CRLF}", request.method, request.path);
    head.push_str(&format!("Host: {}{CRLF}", target.authority()));
    for (name, value) in &request.headers {
        head.push_str(&format!("{name}: {value}{CRLF}"));
    }
    if !request.body.is_empty() {
        head.push_str(&format!("Content-Length: {}{CRLF}", request.body.len()));
    }
    head.push_str(CRLF);
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(&request.body);
    bytes
}

fn read_response(stream: &mut dyn Stream, head_only: bool) -> io::Result<RawResponse> {
    let mut buffer = Vec::new();
    let head_end = loop {
        if let Some(position) = find(&buffer, HEADER_TERMINATOR) {
            break position;
        }
        if read_more(stream, &mut buffer)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed before the response headers ended",
            ));
        }
    };

    let (status_line, status, headers) = parse_head(&buffer[..head_end])?;
    let mut rest = buffer[head_end + HEADER_TERMINATOR.len()..].to_vec();

    let body = if head_only || STATUSES_WITHOUT_BODY.contains(&status) || (100..200).contains(&status) {
        Vec::new()
    } else if header_value(&headers, HEADER_TRANSFER_ENCODING)
        .is_some_and(|value| value.eq_ignore_ascii_case(ENCODING_CHUNKED))
    {
        read_chunked(stream, rest)?
    } else if let Some(length) = header_value(&headers, HEADER_CONTENT_LENGTH) {
        let length = length
            .trim()
            .parse::<usize>()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid Content-Length"))?;
        while rest.len() < length {
            if read_more(stream, &mut rest)? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("connection closed after {} of {length} body bytes", rest.len()),
                ));
            }
        }
        rest.truncate(length);
        rest
    } else {
        // No framing: the body runs until the service closes the connection.
        loop {
            match read_more(stream, &mut rest) {
                Ok(0) => break,
                Ok(_) => {}
                Err(error) if is_timeout(&error) => break,
                Err(error) => return Err(error),
            }
        }
        rest
    };

    Ok(RawResponse {
        status_line,
        status,
        headers,
        body,
    })
}

fn read_more(stream: &mut dyn Stream, buffer: &mut Vec<u8>) -> io::Result<usize> {
    let mut chunk = [0u8; READ_BUFFER_BYTES];
    let read = stream.read(&mut chunk)?;
    buffer.extend_from_slice(&chunk[..read]);
    Ok(read)
}

fn read_chunked(stream: &mut dyn Stream, mut pending: Vec<u8>) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let line_end = loop {
            if let Some(position) = find(&pending, CRLF.as_bytes()) {
                break position;
            }
            if read_more(stream, &mut pending)? == 0 {
                return Ok(body);
            }
        };
        let size_text = String::from_utf8_lossy(&pending[..line_end]).to_string();
        let size_text = size_text.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"))?;
        pending.drain(..line_end + CRLF.len());
        if size == 0 {
            return Ok(body);
        }
        while pending.len() < size + CRLF.len() {
            if read_more(stream, &mut pending)? == 0 {
                break;
            }
        }
        let available = size.min(pending.len());
        body.extend_from_slice(&pending[..available]);
        pending.drain(..(size + CRLF.len()).min(pending.len()));
    }
}

/// Splits a response head into its status line, status code and headers.
pub fn parse_head(head: &[u8]) -> io::Result<ResponseHead> {
    let text = String::from_utf8_lossy(head);
    let mut lines = text.split(CRLF);
    let status_line = lines
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "empty response"))?
        .to_string();
    let status = status_line
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid status line"))?;
    let headers = lines
        .filter(|line| !line.is_empty())
        .map(|line| match line.split_once(':') {
            Some((name, value)) => (name.to_string(), value.trim_start().to_string()),
            None => (line.to_string(), String::new()),
        })
        .collect();
    Ok((status_line, status, headers))
}

pub fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_target_urls() {
        let target = Target::parse("https://127.0.0.1:9101/").unwrap();
        assert_eq!(target.scheme, Scheme::Https);
        assert_eq!(target.authority(), "127.0.0.1:9101");
        assert!(Target::parse("ftp://127.0.0.1:21").is_err());
        assert!(Target::parse("http://127.0.0.1").is_err());
    }

    #[test]
    fn keeps_duplicate_headers_and_status_line_quirks() {
        let head = b"HTTP/1.1 200 OK \r\nContent-Type: text/html\r\nContent-Type: text/plain";
        let (status_line, status, headers) = parse_head(head).unwrap();
        assert_eq!(status_line, "HTTP/1.1 200 OK ");
        assert_eq!(status, 200);
        assert_eq!(
            headers,
            vec![
                ("Content-Type".to_string(), "text/html".to_string()),
                ("Content-Type".to_string(), "text/plain".to_string()),
            ]
        );
    }

    #[test]
    fn encodes_body_with_content_length() {
        let target = Target::parse("http://127.0.0.1:9100").unwrap();
        let request = RawRequest {
            method: "POST".to_string(),
            path: "/read".to_string(),
            headers: vec![("Content-Type".to_string(), "text/plain".to_string())],
            body: b"{}".to_vec(),
        };
        let encoded = String::from_utf8(encode_request(&target, &request)).unwrap();
        assert_eq!(
            encoded,
            "POST /read HTTP/1.1\r\nHost: 127.0.0.1:9100\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\r\n{}"
        );
    }

    #[test]
    fn rejects_a_body_shorter_than_its_content_length() {
        let mut stream = io::Cursor::new(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort".to_vec());
        let error = read_response(&mut stream, false).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn reads_exactly_the_declared_body() {
        let mut stream = io::Cursor::new(b"HTTP/1.1 200 OK \r\nContent-Length: 4\r\n\r\nbodyEXTRA".to_vec());
        let response = read_response(&mut stream, false).unwrap();
        assert_eq!(response.body, b"body");
        assert_eq!(response.status_line, "HTTP/1.1 200 OK ");
    }

    #[test]
    fn head_and_bodyless_statuses_have_no_body() {
        let mut head = io::Cursor::new(b"HTTP/1.1 200 OK\r\nContent-Length: 300\r\n\r\n".to_vec());
        assert!(read_response(&mut head, true).unwrap().body.is_empty());
        let mut no_content = io::Cursor::new(b"HTTP/1.1 204 No Content\r\n\r\n".to_vec());
        assert!(read_response(&mut no_content, false).unwrap().body.is_empty());
    }

    #[test]
    fn decodes_chunked_bodies() {
        let mut stream = io::Cursor::new(b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n".to_vec());
        let body = read_chunked(&mut stream, Vec::new()).unwrap();
        assert_eq!(body, b"Wikipedia");
    }
}
