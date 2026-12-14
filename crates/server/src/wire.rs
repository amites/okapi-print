//! Response construction.
//!
//! The reference service has a few habits on the wire that no client should
//! depend on but that the conformance fixtures record: a space after every
//! reason phrase, and `Content-Type` sent twice on some responses. They are
//! all produced here so the handlers stay free of them.

use bytes::Bytes;
use http_body_util::Full;
use hyper::ext::ReasonPhrase;
use hyper::header::{HeaderName, HeaderValue, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE};
use hyper::{Response, StatusCode};

pub type Body = Full<Bytes>;

pub const TYPE_HTML: &str = "text/html";
pub const TYPE_HTML_UTF8: &str = "text/html; charset=UTF-8";
pub const TYPE_PLAIN: &str = "text/plain";
pub const TYPE_JSON: &str = "application/json";

const REASON_OK: &[u8] = b"OK ";
const REASON_NOT_FOUND: &[u8] = b"Not Found ";
const REASON_FORBIDDEN: &[u8] = b"Forbidden ";
const REASON_TOO_LARGE: &[u8] = b"Payload Too Large ";
const REASON_TIMEOUT: &[u8] = b"Request Timeout ";
const REASON_BAD_REQUEST: &[u8] = b"Bad Request ";
const REASON_BUSY: &[u8] = b"Service Unavailable ";
const REASON_SERVER_ERROR: &[u8] = b"Internal Server Error ";

const KEEP_ALIVE: &str = "keep-alive";
const CLOSE: &str = "close";
const NOSNIFF: &str = "nosniff";
const ALLOW_CREDENTIALS: &str = "true";
const ALLOW_PRIVATE_NETWORK: &str = "true";
const ALLOW_ANY_ORIGIN: &str = "*";
const ALLOWED_METHODS: &str = "POST, GET, OPTIONS, DELETE, PUT, HEAD";
const ALLOWED_HEADERS: &str = "origin, content-type";
const PREFLIGHT_BODY: &str = "null";
const NOT_FOUND_BODY: &str = "Not Found";

const HEADER_ALLOW_ORIGIN: HeaderName = HeaderName::from_static("access-control-allow-origin");
const HEADER_ALLOW_CREDENTIALS: HeaderName =
    HeaderName::from_static("access-control-allow-credentials");
const HEADER_ALLOW_PRIVATE_NETWORK: HeaderName =
    HeaderName::from_static("access-control-allow-private-network");
const HEADER_ALLOW_METHODS: HeaderName = HeaderName::from_static("access-control-allow-methods");
const HEADER_ALLOW_HEADERS: HeaderName = HeaderName::from_static("access-control-allow-headers");
const HEADER_NOSNIFF: HeaderName = HeaderName::from_static("x-content-type-options");

/// The value for `Access-Control-Allow-Origin` on a response to an allowed
/// request: the requesting origin, or the literal `null` when the request
/// named none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowOrigin(pub String);

impl AllowOrigin {
    pub const NONE_NAMED: &'static str = "null";

    pub fn none_named() -> AllowOrigin {
        AllowOrigin(Self::NONE_NAMED.to_string())
    }
}

fn reason(status: StatusCode) -> Option<&'static [u8]> {
    match status {
        StatusCode::OK => Some(REASON_OK),
        StatusCode::NOT_FOUND => Some(REASON_NOT_FOUND),
        StatusCode::FORBIDDEN => Some(REASON_FORBIDDEN),
        StatusCode::PAYLOAD_TOO_LARGE => Some(REASON_TOO_LARGE),
        StatusCode::REQUEST_TIMEOUT => Some(REASON_TIMEOUT),
        StatusCode::BAD_REQUEST => Some(REASON_BAD_REQUEST),
        StatusCode::SERVICE_UNAVAILABLE => Some(REASON_BUSY),
        StatusCode::INTERNAL_SERVER_ERROR => Some(REASON_SERVER_ERROR),
        _ => None,
    }
}

fn value(text: &str) -> HeaderValue {
    HeaderValue::from_str(text).unwrap_or_else(|_| HeaderValue::from_static(AllowOrigin::NONE_NAMED))
}

fn response(status: StatusCode, content_types: &[&str], body: Bytes) -> Response<Body> {
    let mut response = Response::new(Full::new(body));
    *response.status_mut() = status;
    if let Some(reason) = reason(status) {
        response
            .extensions_mut()
            .insert(ReasonPhrase::from_static(reason));
    }
    for content_type in content_types {
        response.headers_mut().append(CONTENT_TYPE, value(content_type));
    }
    response
        .headers_mut()
        .insert(CONNECTION, HeaderValue::from_static(KEEP_ALIVE));
    response
}

fn with_cors(mut response: Response<Body>, origin: &AllowOrigin) -> Response<Body> {
    let headers = response.headers_mut();
    headers.insert(HEADER_ALLOW_ORIGIN, value(&origin.0));
    headers.insert(HEADER_ALLOW_CREDENTIALS, HeaderValue::from_static(ALLOW_CREDENTIALS));
    response
}

/// A successful answer. `content_type` is the real type of the body; `None`
/// is for the endpoints where the reference service names none.
pub fn ok(origin: &AllowOrigin, content_type: Option<&str>, body: impl Into<Bytes>) -> Response<Body> {
    ok_as(origin, TYPE_HTML, content_type, body)
}

/// Like [`ok`], with the leading `Content-Type` chosen by the caller.
pub fn ok_as(
    origin: &AllowOrigin,
    leading_type: &str,
    content_type: Option<&str>,
    body: impl Into<Bytes>,
) -> Response<Body> {
    let mut types = vec![leading_type];
    types.extend(content_type);
    let mut response = with_cors(response(StatusCode::OK, &types, body.into()), origin);
    response
        .headers_mut()
        .insert(HEADER_NOSNIFF, HeaderValue::from_static(NOSNIFF));
    response
}

/// A failed request. The reference service reports every failure, including
/// malformed input, as a 500 with a short plain-text reason or no body.
pub fn failure(origin: &AllowOrigin, message: &str) -> Response<Body> {
    with_cors(
        response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &[TYPE_PLAIN],
            Bytes::copy_from_slice(message.as_bytes()),
        ),
        origin,
    )
}

pub fn not_found() -> Response<Body> {
    response(StatusCode::NOT_FOUND, &[TYPE_PLAIN], Bytes::from_static(NOT_FOUND_BODY.as_bytes()))
}

/// A request this service refuses outright. The reference service has no
/// equivalent; see `origin.rs` for when this is sent.
pub fn refused(status: StatusCode, message: &'static str) -> Response<Body> {
    response(status, &[TYPE_PLAIN], Bytes::from_static(message.as_bytes()))
}

/// Like [`refused`], for a request whose body was abandoned part-way: the
/// connection cannot be used again.
pub fn refused_and_closed(status: StatusCode, message: &'static str) -> Response<Body> {
    let mut response = refused(status, message);
    response
        .headers_mut()
        .insert(CONNECTION, HeaderValue::from_static(CLOSE));
    response
}

/// The answer to a browser preflight. It grants nothing by itself: the
/// request that follows is still checked against the allowed origins.
pub fn preflight() -> Response<Body> {
    let mut response = response(
        StatusCode::OK,
        &[TYPE_PLAIN],
        Bytes::from_static(PREFLIGHT_BODY.as_bytes()),
    );
    let headers = response.headers_mut();
    headers.insert(HEADER_ALLOW_ORIGIN, HeaderValue::from_static(ALLOW_ANY_ORIGIN));
    headers.insert(
        HEADER_ALLOW_PRIVATE_NETWORK,
        HeaderValue::from_static(ALLOW_PRIVATE_NETWORK),
    );
    headers.insert(HEADER_ALLOW_METHODS, HeaderValue::from_static(ALLOWED_METHODS));
    headers.insert(HEADER_ALLOW_HEADERS, HeaderValue::from_static(ALLOWED_HEADERS));
    response
}

/// Turns a response into the answer to a `HEAD` request: same headers,
/// including the length the body would have had, and no body.
pub fn without_body(response: Response<Body>) -> Response<Body> {
    use hyper::body::Body as _;
    let (mut parts, body) = response.into_parts();
    if let Some(length) = body.size_hint().exact() {
        parts.headers.insert(CONTENT_LENGTH, HeaderValue::from(length));
    }
    Response::from_parts(parts, Full::new(Bytes::new()))
}
