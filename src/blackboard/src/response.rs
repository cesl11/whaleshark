//! Builds HTTP/1.1 responses and writes them to any byte stream.

use std::io::{self, Write};

use crate::request::is_token;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Created,
    NoContent,
    BadRequest,
    NotFound,
    MethodNotAllowed,
    PayloadTooLarge,
    HeadersTooLarge,
    InternalServerError,
    NotImplemented,
    VersionNotSupported,
}

impl Status {
    pub fn code(self) -> u16 {
        self.parts().0
    }

    pub fn reason(self) -> &'static str {
        self.parts().1
    }

    fn parts(self) -> (u16, &'static str) {
        match self {
            Self::Ok => (200, "OK"),
            Self::Created => (201, "Created"),
            Self::NoContent => (204, "No Content"),
            Self::BadRequest => (400, "Bad Request"),
            Self::NotFound => (404, "Not Found"),
            Self::MethodNotAllowed => (405, "Method Not Allowed"),
            Self::PayloadTooLarge => (413, "Content Too Large"),
            Self::HeadersTooLarge => (431, "Request Header Fields Too Large"),
            Self::InternalServerError => (500, "Internal Server Error"),
            Self::NotImplemented => (501, "Not Implemented"),
            Self::VersionNotSupported => (505, "HTTP Version Not Supported"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: Status,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// A response with no headers and an empty body.
    pub fn new(status: Status) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn text(status: Status, body: impl Into<String>) -> Self {
        Self::new(status)
            .with_header("Content-Type", "text/plain; charset=utf-8")
            .with_body(body.into())
    }

    /// Takes a body that is already serialized as JSON.
    pub fn json(status: Status, body: impl Into<Vec<u8>>) -> Self {
        Self::new(status)
            .with_header("Content-Type", "application/json")
            .with_body(body)
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    /// Writes the whole response. `Content-Length` is added automatically.
    ///
    /// Fails with `InvalidInput`, before writing anything, if a header is
    /// invalid or sets `Content-Length` itself.
    pub fn write_to<W: Write>(&self, writer: &mut W) -> io::Result<()> {
        let mut bytes = self.head()?;
        if self.status != Status::NoContent {
            bytes.extend_from_slice(&self.body);
        }
        writer.write_all(&bytes)?;
        writer.flush()
    }

    /// Writes everything except the body, as the answer to a `HEAD` request.
    pub fn write_head_to<W: Write>(&self, writer: &mut W) -> io::Result<()> {
        writer.write_all(&self.head()?)?;
        writer.flush()
    }

    fn head(&self) -> io::Result<Vec<u8>> {
        let mut head = format!(
            "HTTP/1.1 {} {}\r\n",
            self.status.code(),
            self.status.reason()
        );
        for (name, value) in &self.headers {
            // A line break in a value would let it inject headers of its own.
            if !is_token(name)
                || name.eq_ignore_ascii_case("content-length")
                || value.chars().any(|c| c.is_ascii_control() && c != '\t')
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid response header {name:?}"),
                ));
            }
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        // A 204 response must not carry a Content-Length.
        if self.status != Status::NoContent {
            head.push_str(&format!("Content-Length: {}\r\n", self.body.len()));
        }
        head.push_str("\r\n");
        Ok(head.into_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(response: &Response) -> String {
        let mut out = Vec::new();
        response.write_to(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn writes_status_headers_and_body() {
        let response = Response::json(Status::Created, r#"{"id":1}"#).with_header("X-Team", "core");

        assert_eq!(
            written(&response),
            "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nX-Team: core\r\n\
             Content-Length: 8\r\n\r\n{\"id\":1}"
        );
    }

    #[test]
    fn content_length_counts_bytes() {
        assert!(written(&Response::text(Status::Ok, "é")).contains("Content-Length: 2\r\n"));
        assert!(written(&Response::new(Status::NotFound)).contains("Content-Length: 0\r\n"));
    }

    #[test]
    fn no_content_has_neither_body_nor_length() {
        let response = Response::new(Status::NoContent).with_body("ignored");
        assert_eq!(written(&response), "HTTP/1.1 204 No Content\r\n\r\n");
    }

    #[test]
    fn head_keeps_the_length_but_not_the_body() {
        let mut out = Vec::new();
        Response::new(Status::Ok)
            .with_body("hello")
            .write_head_to(&mut out)
            .unwrap();
        assert_eq!(out, b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n");
    }

    #[test]
    fn invalid_headers_write_nothing() {
        for (name, value) in [
            ("X-Team", "a\r\nSet-Cookie: b"),
            ("Bad Name", "x"),
            ("content-length", "3"),
        ] {
            let mut out = Vec::new();
            let error = Response::new(Status::Ok)
                .with_header(name, value)
                .write_to(&mut out)
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert!(out.is_empty());
        }
    }
}
