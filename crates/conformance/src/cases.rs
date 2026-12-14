//! The requests that make up the conformance suite.
//!
//! Request shapes follow what the vendor's published browser client sends:
//! JSON as a plain-text body for `write` and `read`, and a two-part form
//! (`json` + `blob`) for `convert`.

use std::time::Duration;

use serde_json::{json, Value};

use crate::http::{RawRequest, Scheme};

pub const TAG_HARDWARE: &str = "hardware";
pub const TAG_ORIGIN_PROMPT: &str = "origin-prompt";
pub const TAG_SLOW: &str = "slow";
/// The response depends on when the printer answers, so it may hold one
/// answer or several.
pub const TAG_TIMING: &str = "timing";

const METHOD_GET: &str = "GET";
const METHOD_HEAD: &str = "HEAD";
const METHOD_OPTIONS: &str = "OPTIONS";
const METHOD_POST: &str = "POST";

const PATH_AVAILABLE: &str = "/available";
const PATH_DEFAULT: &str = "/default";
const PATH_DEFAULT_PRINTER: &str = "/default?type=printer";
const PATH_DEFAULT_UNKNOWN_TYPE: &str = "/default?type=conformance-unknown";
const PATH_CONFIG: &str = "/config";
const PATH_ROOT: &str = "/";
const PATH_UNKNOWN: &str = "/conformance-unknown-path";
const PATH_WRITE: &str = "/write";
const PATH_READ: &str = "/read";
const PATH_CONVERT: &str = "/convert";

const HEADER_ACCEPT: &str = "Accept";
const HEADER_CONTENT_TYPE: &str = "Content-Type";
const HEADER_ORIGIN: &str = "Origin";
const HEADER_REQUEST_METHOD: &str = "Access-Control-Request-Method";
const HEADER_REQUEST_HEADERS: &str = "Access-Control-Request-Headers";
const HEADER_REQUEST_PRIVATE_NETWORK: &str = "Access-Control-Request-Private-Network";

const ACCEPT_ANY: &str = "*/*";
const CONTENT_TYPE_TEXT: &str = "text/plain;charset=UTF-8";
const CONTENT_TYPE_PNG: &str = "image/png";
const CONTENT_TYPE_PDF: &str = "application/pdf";
const CONTENT_TYPE_OCTET: &str = "application/octet-stream";
const MULTIPART_BOUNDARY: &str = "----ConformanceBoundary7MA4YWxkTrZu0gW";
const FORM_FIELD_JSON: &str = "json";
const FORM_FIELD_BLOB: &str = "blob";

/// A website origin the service has never been asked about.
const UNKNOWN_ORIGIN: &str = "https://conformance-probe.invalid";

/// `~HS` asks a ZPL printer for its host status. It prints nothing.
const HOST_STATUS_COMMAND: &str = "~HS";
const INVALID_JSON_BODY: &str = "{not json";

/// The vendor client always reports this API version for a device.
const CLIENT_DEVICE_VERSION: u64 = 2;
const UNKNOWN_DEVICE_UID: &str = "usb#vid_0000&pid_0000#CONFORMANCE#bus_000#addr_000#model_None";
const UNKNOWN_DEVICE_NAME: &str = "Conformance Unknown Device";

const FORMAT_PNG: &str = "png";
const FORMAT_PDF: &str = "pdf";
const FORMAT_ZPL: &str = "zpl";
const FORMAT_CPCL: &str = "cpcl";
const FORMAT_KPL: &str = "kpl";
const FORMAT_NONE: &str = "none";
const FORMAT_UNKNOWN: &str = "conformance";
const ACTION_RETURN: &str = "return";

const PROBE_PNG: &[u8] = include_bytes!("../assets/probe-16x16.png");
const CHECKER_PNG: &[u8] = include_bytes!("../assets/checker-9x3.png");
const STRIPES_NARROW_PNG: &[u8] = include_bytes!("../assets/stripes-64x1.png");
const STRIPES_PNG: &[u8] = include_bytes!("../assets/stripes-70x2.png");
const GRAY_RAMP_PNG: &[u8] = include_bytes!("../assets/gray-ramp-256x1.png");
const GRAY_GRADIENT_PNG: &[u8] = include_bytes!("../assets/gray-gradient-64x16.png");
const COLOUR_NOISE_PNG: &[u8] = include_bytes!("../assets/colour-noise-40x10.png");
const ALPHA_PNG: &[u8] = include_bytes!("../assets/alpha-8x1.png");
const PATTERN_PNG: &[u8] = include_bytes!("../assets/pattern-200x120.png");
const PROBE_PDF: &[u8] = include_bytes!("../assets/probe-blank.pdf");
const PROBE_GARBAGE: &[u8] = b"conformance: not an image";

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const SLOW_TIMEOUT: Duration = Duration::from_secs(20);
const ORIGIN_PROMPT_TIMEOUT: Duration = Duration::from_secs(6);
const SETTLE_AFTER_WRITE: Duration = Duration::from_millis(750);

#[derive(Debug, Clone)]
pub struct Case {
    pub id: &'static str,
    pub description: &'static str,
    pub scheme: Scheme,
    pub tags: Vec<&'static str>,
    pub request: RawRequest,
    pub timeout: Duration,
    /// Pause after the request so the printer can answer before the next case.
    pub settle: Duration,
    /// Sent repeatedly, unrecorded, until it returns an empty body. Used to
    /// empty the printer's output buffer so the case starts from a known state.
    pub drain: Option<RawRequest>,
    /// Repeat the request until its response has a body. A printer answers a
    /// query some time after the write returns, so one read can come back
    /// empty with the answer arriving in the next; the vendor client retries
    /// reads for the same reason.
    pub retry_until_body: bool,
    /// Sent once, unrecorded, if half the retries pass without a body. Some
    /// printers only deliver an answer when the next command arrives.
    pub nudge: Option<RawRequest>,
}

impl Case {
    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.contains(&tag)
    }
}

/// Turns the service's description of a device into what the client sends back.
pub fn client_device(reported: &Value) -> Value {
    json!({
        "name": reported.get("name").cloned().unwrap_or(Value::Null),
        "uid": reported.get("uid").cloned().unwrap_or(Value::Null),
        "connection": reported.get("connection").cloned().unwrap_or(Value::Null),
        "deviceType": reported.get("deviceType").cloned().unwrap_or(Value::Null),
        "version": CLIENT_DEVICE_VERSION,
        "provider": reported.get("provider").cloned().unwrap_or(Value::Null),
        "manufacturer": reported.get("manufacturer").cloned().unwrap_or(Value::Null),
    })
}

fn unknown_device(provider: &Value) -> Value {
    json!({
        "name": UNKNOWN_DEVICE_NAME,
        "uid": UNKNOWN_DEVICE_UID,
        "connection": "usb",
        "deviceType": "printer",
        "version": CLIENT_DEVICE_VERSION,
        "provider": provider,
        "manufacturer": "Conformance",
    })
}

fn request(method: &str, path: &str, headers: &[(&str, &str)], body: Vec<u8>) -> RawRequest {
    let mut all = vec![(HEADER_ACCEPT.to_string(), ACCEPT_ANY.to_string())];
    all.extend(
        headers
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string())),
    );
    RawRequest {
        method: method.to_string(),
        path: path.to_string(),
        headers: all,
        body,
    }
}

fn get(path: &str) -> RawRequest {
    request(METHOD_GET, path, &[], Vec::new())
}

fn post_text(path: &str, body: &str) -> RawRequest {
    request(
        METHOD_POST,
        path,
        &[(HEADER_CONTENT_TYPE, CONTENT_TYPE_TEXT)],
        body.as_bytes().to_vec(),
    )
}

fn post_form(path: &str, json_part: &Value, blob: &[u8], blob_type: &str) -> RawRequest {
    let content_type = format!("multipart/form-data; boundary={MULTIPART_BOUNDARY}");
    request(
        METHOD_POST,
        path,
        &[(HEADER_CONTENT_TYPE, &content_type)],
        encode_form(json_part, blob, blob_type),
    )
}

pub fn encode_form(json_part: &Value, blob: &[u8], blob_type: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{MULTIPART_BOUNDARY}\r\nContent-Disposition: form-data; name=\"{FORM_FIELD_JSON}\"\r\n\r\n{json_part}\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{MULTIPART_BOUNDARY}\r\nContent-Disposition: form-data; name=\"{FORM_FIELD_BLOB}\"; filename=\"{FORM_FIELD_BLOB}\"\r\nContent-Type: {blob_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(blob);
    body.extend_from_slice(format!("\r\n--{MULTIPART_BOUNDARY}--\r\n").as_bytes());
    body
}

fn convert_options(from: &str, to: &str) -> Value {
    // No device is sent with conversions, so the service has nowhere to print to.
    json!({ "options": { "fromFormat": from, "toFormat": to, "action": ACTION_RETURN } })
}

fn case(id: &'static str, description: &'static str, request: RawRequest) -> Case {
    Case {
        id,
        description,
        scheme: Scheme::Http,
        tags: Vec::new(),
        request,
        timeout: DEFAULT_TIMEOUT,
        settle: Duration::ZERO,
        drain: None,
        retry_until_body: false,
        nudge: None,
    }
}

fn tagged(mut case: Case, tag: &'static str) -> Case {
    case.tags.push(tag);
    if tag == TAG_SLOW {
        case.timeout = SLOW_TIMEOUT;
    }
    case
}

/// Builds the suite. `default_device` is what the target reported for
/// `/default?type=printer`; cases that talk to a printer are left out without it.
pub fn build(default_device: Option<&Value>) -> Vec<Case> {
    let provider = default_device
        .and_then(|device| device.get("provider").cloned())
        .unwrap_or(Value::Null);
    let unknown = unknown_device(&provider);

    let mut cases = vec![
        tagged(
            case("get-available", "Lists connected devices", get(PATH_AVAILABLE)),
            TAG_HARDWARE,
        ),
        tagged(
            case("head-available", "HEAD on the device list", request(METHOD_HEAD, PATH_AVAILABLE, &[], Vec::new())),
            TAG_HARDWARE,
        ),
        tagged(
            case("get-default", "Default device as human-readable text", get(PATH_DEFAULT)),
            TAG_HARDWARE,
        ),
        tagged(
            case("get-default-printer", "Default printer as JSON", get(PATH_DEFAULT_PRINTER)),
            TAG_HARDWARE,
        ),
        case(
            "get-default-unknown-type",
            "Default device for a device type that does not exist",
            get(PATH_DEFAULT_UNKNOWN_TYPE),
        ),
        case("get-config", "Application configuration", get(PATH_CONFIG)),
        Case {
            scheme: Scheme::Https,
            ..case("https-get-config", "Application configuration over TLS", get(PATH_CONFIG))
        },
        case("get-root", "Request for the root path", get(PATH_ROOT)),
        case("get-unknown-path", "Request for a path that is not an endpoint", get(PATH_UNKNOWN)),
        case(
            "options-write-preflight",
            "Browser preflight for a write from an unknown website",
            request(
                METHOD_OPTIONS,
                PATH_WRITE,
                &[
                    (HEADER_ORIGIN, UNKNOWN_ORIGIN),
                    (HEADER_REQUEST_METHOD, METHOD_POST),
                    (HEADER_REQUEST_HEADERS, "content-type"),
                    (HEADER_REQUEST_PRIVATE_NETWORK, "true"),
                ],
                Vec::new(),
            ),
        ),
        case(
            "post-write-invalid-json",
            "Write with a body that is not JSON",
            post_text(PATH_WRITE, INVALID_JSON_BODY),
        ),
        case("post-write-empty-body", "Write with no body", post_text(PATH_WRITE, "")),
        case("post-read-empty-body", "Read with no body", post_text(PATH_READ, "")),
        tagged(
            case(
                "post-write-unknown-device",
                "Write to a device that is not connected",
                post_text(
                    PATH_WRITE,
                    &json!({ "device": unknown, "data": HOST_STATUS_COMMAND }).to_string(),
                ),
            ),
            TAG_SLOW,
        ),
        tagged(
            case(
                "post-read-unknown-device",
                "Read from a device that is not connected",
                post_text(PATH_READ, &json!({ "device": unknown }).to_string()),
            ),
            TAG_SLOW,
        ),
        case(
            "post-convert-png-zpl",
            "Convert a PNG to ZPL and return it",
            post_form(PATH_CONVERT, &convert_options(FORMAT_PNG, FORMAT_ZPL), PROBE_PNG, CONTENT_TYPE_PNG),
        ),
        case(
            "post-convert-png-cpcl",
            "Convert a PNG to CPCL and return it",
            post_form(PATH_CONVERT, &convert_options(FORMAT_PNG, FORMAT_CPCL), PROBE_PNG, CONTENT_TYPE_PNG),
        ),
        case(
            "post-convert-unknown-format",
            "Convert from a format the service does not list",
            post_form(
                PATH_CONVERT,
                &convert_options(FORMAT_UNKNOWN, FORMAT_ZPL),
                PROBE_GARBAGE,
                CONTENT_TYPE_OCTET,
            ),
        ),
        case(
            "post-convert-corrupt-png",
            "Convert a file that claims to be a PNG but is not",
            post_form(PATH_CONVERT, &convert_options(FORMAT_PNG, FORMAT_ZPL), PROBE_GARBAGE, CONTENT_TYPE_PNG),
        ),
        case(
            "post-convert-pdf-without-key",
            "Convert a PDF without a feature key",
            post_form(PATH_CONVERT, &convert_options(FORMAT_PDF, FORMAT_ZPL), PROBE_PDF, CONTENT_TYPE_PDF),
        ),
    ];

    // More conversions, chosen to pin down how images become one-bit data:
    // odd widths, grey levels, colour, transparency and long rows.
    let conversions: [(&'static str, &'static str, &str, &[u8]); 13] = [
        ("post-convert-checker-zpl", "Width that is not a multiple of eight, to ZPL", FORMAT_ZPL, CHECKER_PNG),
        ("post-convert-stripes-zpl", "Width just over 64 pixels, to ZPL", FORMAT_ZPL, STRIPES_PNG),
        ("post-convert-gray-ramp-zpl", "Every grey level in one row, to ZPL", FORMAT_ZPL, GRAY_RAMP_PNG),
        ("post-convert-gray-gradient-zpl", "Grey gradient over several rows, to ZPL", FORMAT_ZPL, GRAY_GRADIENT_PNG),
        ("post-convert-colour-noise-zpl", "Random colours, to ZPL", FORMAT_ZPL, COLOUR_NOISE_PNG),
        ("post-convert-alpha-zpl", "Transparent and opaque pixels, to ZPL", FORMAT_ZPL, ALPHA_PNG),
        ("post-convert-pattern-zpl", "Larger black-and-white pattern, to ZPL", FORMAT_ZPL, PATTERN_PNG),
        ("post-convert-checker-cpcl", "Width that is not a multiple of eight, to CPCL", FORMAT_CPCL, CHECKER_PNG),
        ("post-convert-stripes-narrow-cpcl", "Exactly 64 pixels wide, to CPCL", FORMAT_CPCL, STRIPES_NARROW_PNG),
        ("post-convert-stripes-cpcl", "Width just over 64 pixels, to CPCL", FORMAT_CPCL, STRIPES_PNG),
        ("post-convert-pattern-cpcl", "Larger black-and-white pattern, to CPCL", FORMAT_CPCL, PATTERN_PNG),
        ("post-convert-png-kpl", "Convert a PNG to KPL and return it", FORMAT_KPL, PROBE_PNG),
        ("post-convert-png-none", "Convert a PNG to nothing", FORMAT_NONE, PROBE_PNG),
    ];
    for (id, description, to, image) in conversions {
        cases.push(case(
            id,
            description,
            post_form(PATH_CONVERT, &convert_options(FORMAT_PNG, to), image, CONTENT_TYPE_PNG),
        ));
    }

    if let Some(reported) = default_device {
        let device = client_device(reported);
        let read_body = json!({ "device": device }).to_string();
        let status_query = post_text(
            PATH_WRITE,
            &json!({ "device": device, "data": HOST_STATUS_COMMAND }).to_string(),
        );
        cases.push(Case {
            drain: Some(post_text(PATH_READ, &read_body)),
            ..tagged(
                case(
                    "post-read-idle",
                    "Read when the printer has nothing to say",
                    post_text(PATH_READ, &read_body),
                ),
                TAG_HARDWARE,
            )
        });
        cases.push(Case {
            settle: SETTLE_AFTER_WRITE,
            ..tagged(
                case(
                    "post-write-host-status",
                    "Send a status query that prints nothing",
                    status_query.clone(),
                ),
                TAG_HARDWARE,
            )
        });
        cases.push(Case {
            retry_until_body: true,
            nudge: Some(status_query),
            ..tagged(
                tagged(
                    case(
                        "post-read-host-status",
                        "Read the printer's answer to the status query",
                        post_text(PATH_READ, &read_body),
                    ),
                    TAG_HARDWARE,
                ),
                TAG_TIMING,
            )
        });
    }

    cases.push(Case {
        timeout: ORIGIN_PROMPT_TIMEOUT,
        ..tagged(
            case(
                "get-available-unknown-origin",
                "Device list requested by a website the user has not approved",
                request(METHOD_GET, PATH_AVAILABLE, &[(HEADER_ORIGIN, UNKNOWN_ORIGIN)], Vec::new()),
            ),
            TAG_ORIGIN_PROMPT,
        )
    });

    cases
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn reported_device() -> Value {
        json!({
            "deviceType": "printer",
            "uid": "usb#vid_0a5f&pid_0185#SERIAL0001#bus_000#addr_000#model_Example",
            "provider": "example.Provider",
            "name": "Example (SERIAL0001)",
            "connection": "usb",
            "version": 5,
            "manufacturer": "Example",
        })
    }

    #[test]
    fn case_ids_are_unique() {
        let device = reported_device();
        let cases = build(Some(&device));
        let ids: HashSet<_> = cases.iter().map(|case| case.id).collect();
        assert_eq!(ids.len(), cases.len());
    }

    #[test]
    fn printer_cases_need_a_device() {
        let without = build(None);
        assert!(without.iter().all(|case| !case.id.starts_with("post-read-host")));
        let device = reported_device();
        let with = build(Some(&device));
        assert!(with.len() > without.len());
    }

    #[test]
    fn client_device_reports_the_client_api_version() {
        let device = client_device(&reported_device());
        assert_eq!(device["version"], CLIENT_DEVICE_VERSION);
        assert_eq!(device["uid"], reported_device()["uid"]);
    }

    #[test]
    fn no_conversion_case_names_a_device() {
        // A conversion that carries a device could be printed by the service.
        for case in build(Some(&reported_device())) {
            if case.request.path == PATH_CONVERT {
                let body = String::from_utf8_lossy(&case.request.body);
                assert!(!body.contains("\"device\""), "{} sends a device", case.id);
            }
        }
    }

    #[test]
    fn only_the_status_query_is_written_to_a_real_printer() {
        let device = reported_device();
        for case in build(Some(&device)) {
            let mut writes = Vec::new();
            if case.request.path == PATH_WRITE && case.has_tag(TAG_HARDWARE) {
                writes.push(case.request.clone());
            }
            writes.extend(case.nudge.clone());
            writes.extend(case.drain.clone().filter(|request| request.path == PATH_WRITE));
            for write in writes {
                assert_eq!(write.path, PATH_WRITE);
                let body: Value = serde_json::from_slice(&write.body).unwrap();
                assert_eq!(body["data"], HOST_STATUS_COMMAND);
            }
        }
    }
}
