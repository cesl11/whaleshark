//! Reads HTTP/1.x requests from any buffered byte stream.

use std::fmt;
use std::io::{self, BufRead, Read};

use crate::response::Status;

/// Largest request line plus headers accepted, in bytes.
pub const MAX_HEAD_BYTES: usize = 16 * 1024;
/// Largest body accepted, in bytes.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Head,
    Post,
    Put,
    Patch,
    Delete,
    Options,
}

impl Method {
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "GET" => Self::Get,
            "HEAD" => Self::Head,
            "POST" => Self::Post,
            "PUT" => Self::Put,
            "PATCH" => Self::Patch,
            "DELETE" => Self::Delete,
            "OPTIONS" => Self::Options,
            _ => return None,
        })
    }
}

#[derive(Debug)]
pub enum RequestError {
    /// The connection failed, timed out or closed partway through a request.
    Io(io::Error),
    Malformed(&'static str),
    HeadTooLarge,
    BodyTooLarge,
    UnsupportedMethod,
    UnsupportedTransferEncoding,
    UnsupportedVersion,
}

impl RequestError {
    /// The status to answer with, or `None` when the connection itself failed.
    ///
    /// After any error, close the connection: the position of the next request
    /// in the stream is no longer known.
    pub fn status(&self) -> Option<Status> {
        Some(match self {
            Self::Io(_) => return None,
            Self::Malformed(_) => Status::BadRequest,
            Self::HeadTooLarge => Status::HeadersTooLarge,
            Self::BodyTooLarge => Status::PayloadTooLarge,
            Self::UnsupportedMethod | Self::UnsupportedTransferEncoding => Status::NotImplemented,
            Self::UnsupportedVersion => Status::VersionNotSupported,
        })
    }
}

impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "connection error: {error}"),
            Self::Malformed(reason) => write!(f, "malformed request: {reason}"),
            Self::HeadTooLarge => f.write_str("request headers are too large"),
            Self::BodyTooLarge => f.write_str("request body is too large"),
            Self::UnsupportedMethod => f.write_str("unsupported method"),
            Self::UnsupportedTransferEncoding => f.write_str("unsupported transfer encoding"),
            Self::UnsupportedVersion => f.write_str("unsupported HTTP version"),
        }
    }
}

impl std::error::Error for RequestError {}

impl From<io::Error> for RequestError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub method: Method,
    /// Percent-decoded path, without the query string. It may contain `..`,
    /// so check it before using it to open a file.
    pub path: String,
    /// Decoded query parameters, in the order received.
    pub query: Vec<(String, String)>,
    /// Headers in the order received, with lowercase names.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    keep_alive: bool,
}

impl Request {
    /// Reads one request and leaves the reader at the start of the next one.
    ///
    /// Returns `Ok(None)` if the client closed the connection before sending
    /// anything, which is how a kept-alive connection normally ends.
    pub fn read_from<R: BufRead>(reader: &mut R) -> Result<Option<Self>, RequestError> {
        let mut head_budget = MAX_HEAD_BYTES;

        let Some(line) = read_line(reader, &mut head_budget)? else {
            return Ok(None);
        };
        let mut parts = line.split(' ');
        let (Some(method), Some(target), Some(version), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(RequestError::Malformed("invalid request line"));
        };
        let http_1_1 = match version {
            "HTTP/1.1" => true,
            "HTTP/1.0" => false,
            _ if version.starts_with("HTTP/") => return Err(RequestError::UnsupportedVersion),
            _ => return Err(RequestError::Malformed("invalid request line")),
        };
        let method = Method::parse(method).ok_or(RequestError::UnsupportedMethod)?;
        let (path, query) = parse_target(target)?;

        let headers = read_headers(reader, &mut head_budget)?;
        if http_1_1 && values(&headers, "host").count() != 1 {
            return Err(RequestError::Malformed("expected exactly one Host header"));
        }

        let mut body = vec![0; body_length(&headers)?];
        reader.read_exact(&mut body)?;

        let keep_alive = if has_connection_option(&headers, "close") {
            false
        } else {
            http_1_1 || has_connection_option(&headers, "keep-alive")
        };

        Ok(Some(Self {
            method,
            path,
            query,
            headers,
            body,
            keep_alive,
        }))
    }

    /// The first value of a header. The name is matched ignoring case.
    pub fn header(&self, name: &str) -> Option<&str> {
        values(&self.headers, name).next()
    }

    /// The first value of a query parameter.
    pub fn query_param(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// Whether the client expects the connection to stay open afterwards.
    pub fn keep_alive(&self) -> bool {
        self.keep_alive
    }
}

/// Reads one line without its ending. `None` means the stream had already ended.
fn read_line<R: BufRead>(
    reader: &mut R,
    budget: &mut usize,
) -> Result<Option<String>, RequestError> {
    let mut line = Vec::new();
    let read = reader
        .by_ref()
        .take(*budget as u64)
        .read_until(b'\n', &mut line)?;

    if line.pop_if(|byte| *byte == b'\n').is_none() {
        return if read == *budget {
            Err(RequestError::HeadTooLarge)
        } else if read == 0 {
            Ok(None)
        } else {
            Err(io::Error::from(io::ErrorKind::UnexpectedEof).into())
        };
    }
    *budget -= read;
    line.pop_if(|byte| *byte == b'\r');

    if line.iter().any(|&b| b.is_ascii_control() && b != b'\t') {
        return Err(RequestError::Malformed("control character in headers"));
    }
    String::from_utf8(line)
        .map(Some)
        .map_err(|_| RequestError::Malformed("headers are not valid UTF-8"))
}

fn read_headers<R: BufRead>(
    reader: &mut R,
    budget: &mut usize,
) -> Result<Vec<(String, String)>, RequestError> {
    let mut headers = Vec::new();
    loop {
        let line = read_line(reader, budget)?
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        if line.is_empty() {
            return Ok(headers);
        }
        let (name, value) = line
            .split_once(':')
            .filter(|(name, _)| is_token(name))
            .ok_or(RequestError::Malformed("invalid header"))?;
        headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
    }
}

/// Whether `text` is a valid header name (an RFC 9110 token).
pub(crate) fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn values<'a>(headers: &'a [(String, String)], name: &str) -> impl Iterator<Item = &'a str> {
    headers
        .iter()
        .filter(move |(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn has_connection_option(headers: &[(String, String)], option: &str) -> bool {
    values(headers, "connection")
        .flat_map(|value| value.split(','))
        .any(|item| item.trim().eq_ignore_ascii_case(option))
}

/// Rejects any ambiguity about where the body ends, since a wrong guess would
/// make leftover body bytes look like the next request.
fn body_length(headers: &[(String, String)]) -> Result<usize, RequestError> {
    if values(headers, "transfer-encoding").next().is_some() {
        return Err(RequestError::UnsupportedTransferEncoding);
    }
    let mut lengths = values(headers, "content-length");
    let Some(length) = lengths.next() else {
        return Ok(0);
    };
    if lengths.next().is_some() || length.is_empty() || !length.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(RequestError::Malformed("invalid Content-Length"));
    }
    // Only digits are left, so a parse failure means the number is enormous.
    match length.parse() {
        Ok(length) if length <= MAX_BODY_BYTES => Ok(length),
        _ => Err(RequestError::BodyTooLarge),
    }
}

type Target = (String, Vec<(String, String)>);

fn parse_target(target: &str) -> Result<Target, RequestError> {
    if !target.starts_with('/') {
        return Err(RequestError::Malformed("target must start with '/'"));
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let query = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            // In a query string, unlike in a path, '+' stands for a space.
            Ok((
                percent_decode(&key.replace('+', " "))?,
                percent_decode(&value.replace('+', " "))?,
            ))
        })
        .collect::<Result<_, RequestError>>()?;
    Ok((percent_decode(path)?, query))
}

fn percent_decode(text: &str) -> Result<String, RequestError> {
    const INVALID: RequestError = RequestError::Malformed("invalid percent-encoding");

    let hex = |byte: Option<u8>| {
        byte.and_then(|b| char::from(b).to_digit(16))
            .map(|digit| digit as u8)
            .ok_or(INVALID)
    };
    let mut bytes = text.bytes();
    let mut decoded = Vec::with_capacity(text.len());
    while let Some(byte) = bytes.next() {
        decoded.push(if byte == b'%' {
            hex(bytes.next())? * 16 + hex(bytes.next())?
        } else {
            byte
        });
    }
    String::from_utf8(decoded).map_err(|_| INVALID)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(raw: &str) -> Result<Option<Request>, RequestError> {
        Request::read_from(&mut raw.as_bytes())
    }

    fn status(raw: &str) -> Option<Status> {
        read(raw).unwrap_err().status()
    }

    #[test]
    fn reads_method_path_query_headers_and_body() {
        let request = read(
            "POST /teams/data%20science?topic=a%26b&q=x+y&flag HTTP/1.1\r\n\
             Host: board\r\nContent-Type:  application/json \r\nContent-Length: 8\r\n\r\n{\"a\": 1}",
        )
        .unwrap()
        .unwrap();

        assert_eq!(request.method, Method::Post);
        assert_eq!(request.path, "/teams/data science");
        assert_eq!(request.query_param("topic"), Some("a&b"));
        assert_eq!(request.query_param("q"), Some("x y"));
        assert_eq!(request.query_param("flag"), Some(""));
        assert_eq!(request.query_param("missing"), None);
        assert_eq!(request.header("content-TYPE"), Some("application/json"));
        assert_eq!(request.body, b"{\"a\": 1}");
    }

    #[test]
    fn reads_consecutive_requests_then_end_of_stream() {
        let mut stream: &[u8] = b"POST /a HTTP/1.1\r\nHost: b\r\nContent-Length: 2\r\n\r\nhi\
                                  GET /b HTTP/1.1\r\nHost: b\r\n\r\n";

        let first = Request::read_from(&mut stream).unwrap().unwrap();
        let second = Request::read_from(&mut stream).unwrap().unwrap();

        assert_eq!(
            (first.path.as_str(), first.body.as_slice()),
            ("/a", &b"hi"[..])
        );
        assert_eq!((second.path.as_str(), second.body.len()), ("/b", 0));
        assert!(Request::read_from(&mut stream).unwrap().is_none());
    }

    #[test]
    fn keep_alive_follows_version_and_connection_header() {
        let keep_alive = |raw| read(raw).unwrap().unwrap().keep_alive();

        assert!(keep_alive("GET / HTTP/1.1\r\nHost: b\r\n\r\n"));
        assert!(!keep_alive(
            "GET / HTTP/1.1\r\nHost: b\r\nConnection: Close\r\n\r\n"
        ));
        assert!(!keep_alive("GET / HTTP/1.0\r\n\r\n"));
        assert!(keep_alive(
            "GET / HTTP/1.0\r\nConnection: keep-alive\r\n\r\n"
        ));
    }

    #[test]
    fn rejects_malformed_requests() {
        for raw in [
            "GET /\r\n\r\n",
            "GET  / HTTP/1.1\r\nHost: b\r\n\r\n",
            "GET nowhere HTTP/1.1\r\nHost: b\r\n\r\n",
            "GET /%zz HTTP/1.1\r\nHost: b\r\n\r\n",
            "GET /%f HTTP/1.1\r\nHost: b\r\n\r\n",
            "GET /%ff HTTP/1.1\r\nHost: b\r\n\r\n",
            "GET / HTTP/1.1\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: b\r\nBad Name: x\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: b\r\nContent-Length: +1\r\n\r\nx",
            "GET / HTTP/1.1\r\nHost: b\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nxy",
        ] {
            assert_eq!(status(raw), Some(Status::BadRequest), "{raw:?}");
        }
    }

    #[test]
    fn rejects_unsupported_features() {
        assert_eq!(
            status("BREW / HTTP/1.1\r\nHost: b\r\n\r\n"),
            Some(Status::NotImplemented)
        );
        assert_eq!(
            status("POST / HTTP/1.1\r\nHost: b\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"),
            Some(Status::NotImplemented)
        );
        assert_eq!(
            status("GET / HTTP/2.0\r\n\r\n"),
            Some(Status::VersionNotSupported)
        );
    }

    #[test]
    fn enforces_size_limits() {
        let long = "x".repeat(MAX_HEAD_BYTES);
        assert_eq!(
            status(&format!("GET /{long} HTTP/1.1\r\n\r\n")),
            Some(Status::HeadersTooLarge)
        );
        assert_eq!(
            status(&format!("GET / HTTP/1.1\r\nHost: b\r\nX: {long}\r\n\r\n")),
            Some(Status::HeadersTooLarge)
        );
        for length in [(MAX_BODY_BYTES + 1).to_string(), "9".repeat(40)] {
            assert_eq!(
                status(&format!(
                    "POST / HTTP/1.1\r\nHost: b\r\nContent-Length: {length}\r\n\r\n"
                )),
                Some(Status::PayloadTooLarge)
            );
        }
    }

    #[test]
    fn reports_a_connection_cut_mid_request_as_io() {
        for raw in [
            "GET / HT",
            "GET / HTTP/1.1\r\nHost: b\r\n",
            "POST / HTTP/1.1\r\nHost: b\r\nContent-Length: 5\r\n\r\nhi",
        ] {
            assert!(matches!(read(raw), Err(RequestError::Io(_))), "{raw:?}");
        }
    }
}
