//! Fixture files, the scrubbing applied before they are written, and the
//! comparison used when replaying them.

use std::collections::BTreeMap;

use base64::Engine;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cases::{Case, TAG_HARDWARE, TAG_TIMING};
use crate::http::{Outcome, RawRequest, RawResponse, Scheme};

pub const OUTCOME_RESPONSE: &str = "response";
pub const OUTCOME_TIMEOUT: &str = "timeout";
/// The request could not be completed at all. Never written by a capture.
pub const OUTCOME_TRANSPORT_ERROR: &str = "transport-error";
const SCHEME_HTTP: &str = "http";
const SCHEME_HTTPS: &str = "https";

const HEADER_DATE: &str = "date";
const HEADER_CONTENT_LENGTH: &str = "content-length";
const PLACEHOLDER_DATE: &str = "<date>";
const PLACEHOLDER_SERIAL_PREFIX: &str = "SERIAL";
const PLACEHOLDER_USB_LOCATION: &str = "#bus_000#addr_000#";

/// Captures the serial number inside a USB device identifier.
const USB_SERIAL_PATTERN: &str = r"usb#vid_[0-9a-fA-F]{4}&pid_[0-9a-fA-F]{4}#([^#]+)#";
const USB_LOCATION_PATTERN: &str = r"#bus_\d+#addr_\d+#";
/// A shorter serial cannot be replaced without mangling unrelated text.
const MIN_SCRUBBABLE_SERIAL_CHARS: usize = 4;
/// How a response names the system the service runs on. The fixtures were
/// recorded on macOS.
const PLATFORM_FIELD: &str = "\"platform\":";
const PLATFORM_RECORDED: &str = "macos";
const SKELETON_VALUE: &str = "<value>";
const SKELETON_LABEL_SEPARATOR: &str = ": ";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Body {
    Text(String),
    Base64(String),
}

impl Body {
    pub fn from_bytes(bytes: &[u8]) -> Body {
        match std::str::from_utf8(bytes) {
            Ok(text) => Body::Text(text.to_string()),
            Err(_) => Body::Base64(base64::engine::general_purpose::STANDARD.encode(bytes)),
        }
    }

    fn as_text(&self) -> Option<&str> {
        match self {
            Body::Text(text) => Some(text),
            Body::Base64(_) => None,
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            Body::Text(text) => text.is_empty(),
            Body::Base64(encoded) => encoded.is_empty(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecordedResponse {
    pub status_line: String,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Fixture {
    pub id: String,
    pub description: String,
    pub scheme: String,
    pub tags: Vec<String>,
    pub request: RecordedRequest,
    pub outcome: String,
    pub response: Option<RecordedResponse>,
    /// Why the request could not be completed, for a transport error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Fixture {
    pub fn record(case: &Case, outcome: &std::io::Result<Outcome>) -> Fixture {
        let (outcome, response, error) = match outcome {
            Ok(Outcome::Response(response)) => (OUTCOME_RESPONSE, Some(record_response(response)), None),
            Ok(Outcome::TimedOut) => (OUTCOME_TIMEOUT, None, None),
            Err(error) => (OUTCOME_TRANSPORT_ERROR, None, Some(error.to_string())),
        };
        Fixture {
            id: case.id.to_string(),
            description: case.description.to_string(),
            scheme: match case.scheme {
                Scheme::Http => SCHEME_HTTP.to_string(),
                Scheme::Https => SCHEME_HTTPS.to_string(),
            },
            tags: case.tags.iter().map(|tag| tag.to_string()).collect(),
            request: record_request(&case.request),
            outcome: outcome.to_string(),
            response,
            error,
        }
    }

    /// The fixture as it would have been recorded on another system: a
    /// response that names the platform names that one, and says how long it
    /// is accordingly. Everything else stays as recorded.
    pub fn on_platform(mut self, platform: &str) -> Fixture {
        let Some(RecordedResponse { headers, body: Body::Text(text), .. }) = self.response.as_mut() else {
            return self;
        };
        let recorded_length = text.len().to_string();
        *text = text.replace(
            &format!("{PLATFORM_FIELD}\"{PLATFORM_RECORDED}\""),
            &format!("{PLATFORM_FIELD}\"{platform}\""),
        );
        for (name, value) in headers {
            if name.eq_ignore_ascii_case(HEADER_CONTENT_LENGTH) && *value == recorded_length {
                *value = text.len().to_string();
            }
        }
        self
    }

    pub fn is_transport_error(&self) -> bool {
        self.outcome == OUTCOME_TRANSPORT_ERROR
    }

    fn is_timing(&self) -> bool {
        self.tags.iter().any(|tag| tag == TAG_TIMING)
    }

    /// True when a response arrived and its body is empty.
    pub fn has_empty_body(&self) -> bool {
        self.response.as_ref().is_some_and(|response| response.body.is_empty())
    }

    fn is_hardware(&self) -> bool {
        self.tags.iter().any(|tag| tag == TAG_HARDWARE)
    }
}

fn record_request(request: &RawRequest) -> RecordedRequest {
    RecordedRequest {
        method: request.method.clone(),
        path: request.path.clone(),
        headers: request.headers.clone(),
        body: Body::from_bytes(&request.body),
    }
}

fn record_response(response: &RawResponse) -> RecordedResponse {
    RecordedResponse {
        status_line: response.status_line.clone(),
        status: response.status,
        headers: response.headers.clone(),
        body: Body::from_bytes(&response.body),
    }
}

/// Replaces values that identify one machine's hardware or one moment in time.
///
/// Fixtures are meant to be published, so printer serial numbers must not
/// reach them. The same scrubbing runs on live responses during a replay so
/// both sides of a comparison look alike.
pub struct Scrubber {
    serial_pattern: Regex,
    location_pattern: Regex,
    serials: BTreeMap<String, String>,
}

impl Default for Scrubber {
    fn default() -> Self {
        Scrubber {
            serial_pattern: Regex::new(USB_SERIAL_PATTERN).expect("serial pattern is valid"),
            location_pattern: Regex::new(USB_LOCATION_PATTERN).expect("location pattern is valid"),
            serials: BTreeMap::new(),
        }
    }
}

impl Scrubber {
    /// Remembers every serial number that appears in `text`.
    pub fn learn(&mut self, text: &str) {
        let found: Vec<String> = self
            .serial_pattern
            .captures_iter(text)
            .map(|captures| captures[1].to_string())
            .collect();
        for serial in found {
            let next = self.serials.len() + 1;
            self.serials
                .entry(serial)
                .or_insert_with(|| format!("{PLACEHOLDER_SERIAL_PREFIX}{next:04}"));
        }
    }

    pub fn learn_fixture(&mut self, fixture: &Fixture) {
        if let Some(text) = fixture.request.body.as_text() {
            self.learn(text);
        }
        if let Some(text) = fixture.response.as_ref().and_then(|r| r.body.as_text()) {
            self.learn(text);
        }
    }

    pub fn scrub_text(&self, text: &str) -> String {
        // Longest first, so a serial that contains another is replaced whole.
        let mut serials: Vec<(&String, &String)> = self.serials.iter().collect();
        serials.sort_by_key(|(serial, _)| std::cmp::Reverse(serial.len()));
        let mut scrubbed = text.to_string();
        for (serial, placeholder) in serials {
            if serial.chars().count() >= MIN_SCRUBBABLE_SERIAL_CHARS {
                scrubbed = scrubbed.replace(serial.as_str(), placeholder);
            }
        }
        self.location_pattern
            .replace_all(&scrubbed, PLACEHOLDER_USB_LOCATION)
            .into_owned()
    }

    fn scrub_body(&self, body: &Body) -> Body {
        match body {
            Body::Text(text) => Body::Text(self.scrub_text(text)),
            Body::Base64(encoded) => Body::Base64(encoded.clone()),
        }
    }

    pub fn scrub(&self, fixture: &Fixture) -> Fixture {
        let mut scrubbed = fixture.clone();
        scrubbed.request.body = self.scrub_body(&fixture.request.body);
        if let Some(response) = scrubbed.response.as_mut() {
            response.body = self.scrub_body(&response.body);
            for (name, value) in response.headers.iter_mut() {
                if name.eq_ignore_ascii_case(HEADER_DATE) {
                    *value = PLACEHOLDER_DATE.to_string();
                }
            }
        }
        scrubbed
    }

    /// Serial numbers still present in a scrubbed fixture, wherever they are:
    /// any field of the file, or inside a binary body. A capture must refuse
    /// to write a fixture for which this is not empty.
    pub fn leaks(&self, scrubbed: &Fixture) -> Vec<String> {
        let mut haystacks = vec![serde_json::to_string(scrubbed).unwrap_or_default()];
        let bodies = [
            Some(&scrubbed.request.body),
            scrubbed.response.as_ref().map(|response| &response.body),
        ];
        for body in bodies.into_iter().flatten() {
            if let Body::Base64(encoded) = body {
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded) {
                    haystacks.push(String::from_utf8_lossy(&bytes).into_owned());
                }
            }
        }
        self.serials
            .keys()
            .filter(|serial| haystacks.iter().any(|haystack| haystack.contains(serial.as_str())))
            .cloned()
            .collect()
    }
}

/// How hardware-dependent cases are compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareMatch {
    /// Same structure: JSON keys and value types, text line layout.
    Shape,
    /// Same values. Only meaningful with the printer the fixtures came from.
    Exact,
}

/// Lists every way `actual` differs from `expected`. Empty means conformant.
///
/// Cases tagged as hardware depend on which printer is attached. Unless
/// `hardware_match` is `Exact`, their bodies are compared by shape instead of
/// by value, and their `Content-Length` is ignored.
pub fn differences(expected: &Fixture, actual: &Fixture, hardware_match: HardwareMatch) -> Vec<String> {
    let mut found = Vec::new();
    if actual.is_transport_error() {
        found.push(format!(
            "transport error: {}",
            actual.error.as_deref().unwrap_or("no detail")
        ));
        return found;
    }
    if expected.outcome != actual.outcome {
        found.push(format!(
            "outcome: expected {}, got {}",
            expected.outcome, actual.outcome
        ));
        return found;
    }
    let (Some(want), Some(got)) = (&expected.response, &actual.response) else {
        return found;
    };

    if want.status_line != got.status_line {
        found.push(format!(
            "status line: expected {:?}, got {:?}",
            want.status_line, got.status_line
        ));
    }

    let timing = expected.is_timing();
    let hardware = timing || (expected.is_hardware() && hardware_match == HardwareMatch::Shape);
    let want_headers = comparable_headers(&want.headers, hardware);
    let got_headers = comparable_headers(&got.headers, hardware);
    let before_headers = found.len();
    for header in &want_headers {
        if !got_headers.contains(header) {
            found.push(format!("missing header: {}: {}", header.0, header.1));
        }
    }
    for header in &got_headers {
        if !want_headers.contains(header) {
            found.push(format!("unexpected header: {}: {}", header.0, header.1));
        }
    }
    if found.len() == before_headers && want_headers != got_headers {
        found.push(format!(
            "headers repeat a different number of times: expected {want_headers:?}, got {got_headers:?}"
        ));
    }

    if timing {
        found.extend(timing_body_differences(&want.body, &got.body));
    } else {
        found.extend(body_differences(&want.body, &got.body, hardware));
    }
    found
}

/// Headers as a sorted list with lower-case names; duplicates are kept
/// because the service really does send some headers twice.
fn comparable_headers(headers: &[(String, String)], hardware: bool) -> Vec<(String, String)> {
    let mut comparable: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
        .filter(|(name, _)| !(hardware && name == HEADER_CONTENT_LENGTH))
        .collect();
    comparable.sort();
    comparable
}

fn body_differences(want: &Body, got: &Body, hardware: bool) -> Vec<String> {
    let json = |body: &Body| {
        body.as_text()
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
    };
    match (json(want), json(got)) {
        (Some(want_json), Some(got_json)) => {
            if hardware {
                let mut found = Vec::new();
                shape_differences("$", &want_json, &got_json, &mut found);
                found
            } else if want_json != got_json {
                vec![format!("body: expected {want_json}, got {got_json}")]
            } else {
                Vec::new()
            }
        }
        (Some(_), None) => vec!["body: expected JSON, got something else".to_string()],
        (None, Some(_)) => vec!["body: expected non-JSON, got JSON".to_string()],
        (None, None) => {
            if hardware {
                match (want.as_text(), got.as_text()) {
                    (Some(want_text), Some(got_text)) => {
                        let (want_shape, got_shape) = (text_skeleton(want_text), text_skeleton(got_text));
                        if want_shape != got_shape {
                            vec![format!(
                                "body layout: expected {want_shape:?}, got {got_shape:?}"
                            )]
                        } else {
                            Vec::new()
                        }
                    }
                    // A text body is never matched by bytes that are not text,
                    // and the other way round.
                    (Some(_), None) => vec!["body: expected text, got binary data".to_string()],
                    (None, Some(_)) => vec!["body: expected binary data, got text".to_string()],
                    (None, None) if want.is_empty() != got.is_empty() => vec![format!(
                        "body: expected {}, got {}",
                        emptiness(want),
                        emptiness(got)
                    )],
                    (None, None) => Vec::new(),
                }
            } else if want != got {
                vec![format!("body: expected {want:?}, got {got:?}")]
            } else {
                Vec::new()
            }
        }
    }
}

/// Reduces printer-dependent text to its layout.
///
/// A `Label: value` line keeps its label and loses its value. Any other line
/// keeps its punctuation and control characters, with each run of letters
/// collapsed to `a` and each run of digits to `9`, so a status reply must
/// still have the same framing and the same number of fields.
pub fn text_skeleton(text: &str) -> String {
    text.split('\n')
        .map(|line| match line.split_once(SKELETON_LABEL_SEPARATOR) {
            Some((label, _)) => format!("{label}{SKELETON_LABEL_SEPARATOR}{SKELETON_VALUE}"),
            None => {
                let mut skeleton = String::new();
                for character in line.chars() {
                    let class = if character.is_ascii_digit() {
                        '9'
                    } else if character.is_alphabetic() {
                        'a'
                    } else {
                        character
                    };
                    let repeats_class = matches!(class, '9' | 'a')
                        && (character.is_ascii_digit() || character.is_alphabetic())
                        && skeleton.ends_with(class);
                    if !repeats_class {
                        skeleton.push(class);
                    }
                }
                skeleton
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Compares bodies that may hold a different number of printer answers.
///
/// One answer is the shortest run of lines that the recorded body is a whole
/// number of repeats of. The actual body must be that answer, complete and in
/// order, one or more times, with nothing else.
fn timing_body_differences(want: &Body, got: &Body) -> Vec<String> {
    let (Some(want_text), Some(got_text)) = (want.as_text(), got.as_text()) else {
        return vec!["body: expected text".to_string()];
    };
    if want_text.is_empty() || got_text.is_empty() {
        return if want_text.is_empty() == got_text.is_empty() {
            Vec::new()
        } else {
            vec![format!("body: expected {}, got {}", emptiness(want), emptiness(got))]
        };
    }
    let want_skeleton = text_skeleton(want_text);
    let got_skeleton = text_skeleton(got_text);
    let want_lines: Vec<&str> = want_skeleton.split_inclusive('\n').collect();
    let got_lines: Vec<&str> = got_skeleton.split_inclusive('\n').collect();
    let answer = repeating_unit(&want_lines);
    let whole_repeats = got_lines.len().is_multiple_of(answer.len())
        && got_lines.chunks(answer.len()).all(|chunk| chunk == answer);
    if whole_repeats {
        Vec::new()
    } else {
        vec![format!(
            "body layout: expected one or more repeats of {:?}, got {:?}",
            answer.concat(),
            got_skeleton
        )]
    }
}

/// The shortest prefix that `lines` consists of whole repeats of.
fn repeating_unit<'a, 'b>(lines: &'a [&'b str]) -> &'a [&'b str] {
    (1..=lines.len())
        .filter(|length| lines.len().is_multiple_of(*length))
        .map(|length| &lines[..length])
        .find(|unit| lines.chunks(unit.len()).all(|chunk| chunk == *unit))
        .unwrap_or(lines)
}

fn emptiness(body: &Body) -> &'static str {
    if body.is_empty() {
        "an empty body"
    } else {
        "a non-empty body"
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn shape_differences(path: &str, want: &Value, got: &Value, found: &mut Vec<String>) {
    match (want, got) {
        (Value::Object(want_map), Value::Object(got_map)) => {
            for (key, want_value) in want_map {
                match got_map.get(key) {
                    Some(got_value) => {
                        shape_differences(&format!("{path}.{key}"), want_value, got_value, found)
                    }
                    None => found.push(format!("body: missing key {path}.{key}")),
                }
            }
            for key in got_map.keys() {
                if !want_map.contains_key(key) {
                    found.push(format!("body: unexpected key {path}.{key}"));
                }
            }
        }
        (Value::Array(want_items), Value::Array(got_items)) => {
            // Device lists vary in length; every element must still look like
            // the recorded ones.
            if let Some(want_first) = want_items.first() {
                if got_items.is_empty() {
                    found.push(format!("body: {path} expected at least one element, got none"));
                }
                for (index, got_item) in got_items.iter().enumerate() {
                    shape_differences(&format!("{path}[{index}]"), want_first, got_item, found);
                }
            }
        }
        _ => {
            if type_name(want) != type_name(got) {
                found.push(format!(
                    "body: {path} expected {}, got {}",
                    type_name(want),
                    type_name(got)
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UID: &str = "usb#vid_0a5f&pid_0185#ABC123XYZ#bus_001#addr_007#model_Example";

    fn fixture(tags: &[&str], headers: &[(&str, &str)], body: &str) -> Fixture {
        Fixture {
            id: "example".to_string(),
            description: String::new(),
            scheme: SCHEME_HTTP.to_string(),
            tags: tags.iter().map(|tag| tag.to_string()).collect(),
            request: RecordedRequest {
                method: "GET".to_string(),
                path: "/available".to_string(),
                headers: Vec::new(),
                body: Body::Text(String::new()),
            },
            outcome: OUTCOME_RESPONSE.to_string(),
            response: Some(RecordedResponse {
                status_line: "HTTP/1.1 200 OK ".to_string(),
                status: 200,
                headers: headers
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .collect(),
                body: Body::Text(body.to_string()),
            }),
            error: None,
        }
    }

    #[test]
    fn scrubs_serials_everywhere_they_appear() {
        let mut scrubber = Scrubber::default();
        let text = format!("{{\"uid\":\"{UID}\",\"name\":\"Example (ABC123XYZ)\"}}");
        scrubber.learn(&text);
        let scrubbed = scrubber.scrub_text(&text);
        assert!(!scrubbed.contains("ABC123XYZ"));
        assert!(scrubbed.contains("#SERIAL0001#bus_000#addr_000#"));
        assert!(scrubbed.contains("Example (SERIAL0001)"));
    }

    #[test]
    fn scrubs_the_date_header_and_request_bodies() {
        let mut recorded = fixture(&[], &[("Date", "Mon, 14 Dec 2026 20:18:36 GMT")], "{}");
        recorded.request.body = Body::Text(format!("{{\"device\":{{\"uid\":\"{UID}\"}}}}"));
        let mut scrubber = Scrubber::default();
        scrubber.learn_fixture(&recorded);
        let scrubbed = scrubber.scrub(&recorded);
        assert_eq!(scrubbed.response.unwrap().headers[0].1, PLACEHOLDER_DATE);
        assert!(!format!("{:?}", scrubbed.request.body).contains("ABC123XYZ"));
    }

    #[test]
    fn only_the_platform_and_the_length_change_on_another_system() {
        let recorded = fixture(&[], &[("content-length", "39")], r#"{"name":"macos","platform":"macos","a"}"#);
        let elsewhere = fixture(&[], &[("content-length", "41")], r#"{"name":"macos","platform":"windows","a"}"#);
        assert_eq!(recorded.clone().on_platform("windows"), elsewhere);
        assert_eq!(recorded.clone().on_platform("macos"), recorded);

        // A length that was wrong to begin with is not made right.
        let wrong = fixture(&[], &[("content-length", "7")], r#"{"platform":"macos"}"#);
        assert_eq!(wrong.on_platform("windows").response.unwrap().headers[0].1, "7");
    }

    #[test]
    fn identical_fixtures_have_no_differences() {
        let recorded = fixture(&[], &[("Content-Type", "text/plain")], "{\"a\":1}");
        assert!(differences(&recorded, &recorded, HardwareMatch::Shape).is_empty());
    }

    #[test]
    fn reports_status_header_and_body_differences() {
        let want = fixture(
            &[],
            &[("Content-Type", "text/html"), ("Content-Type", "text/plain")],
            "{\"a\":1}",
        );
        let mut got = fixture(&[], &[("content-type", "text/plain")], "{\"a\":2}");
        got.response.as_mut().unwrap().status_line = "HTTP/1.1 200 OK".to_string();
        let found = differences(&want, &got, HardwareMatch::Shape);
        assert!(found.iter().any(|d| d.starts_with("status line")));
        assert!(found.iter().any(|d| d == "missing header: content-type: text/html"));
        assert!(found.iter().any(|d| d.starts_with("body:")));
    }

    #[test]
    fn notices_a_header_sent_once_instead_of_twice() {
        let want = fixture(&[], &[("A", "1"), ("A", "1")], "");
        let got = fixture(&[], &[("A", "1")], "");
        assert!(!differences(&want, &got, HardwareMatch::Shape).is_empty());
    }

    #[test]
    fn hardware_bodies_are_compared_by_shape() {
        let headers = [("Content-Length", "10")];
        let want = fixture(&[TAG_HARDWARE], &headers, "{\"printer\":[{\"name\":\"A\",\"version\":5}]}");
        let same_shape = fixture(
            &[TAG_HARDWARE],
            &[("Content-Length", "99")],
            "{\"printer\":[{\"name\":\"B\",\"version\":5},{\"name\":\"C\",\"version\":5}]}",
        );
        assert!(differences(&want, &same_shape, HardwareMatch::Shape).is_empty());

        let wrong_type = fixture(&[TAG_HARDWARE], &headers, "{\"printer\":[{\"name\":\"B\",\"version\":\"5\"}]}");
        assert_eq!(
            differences(&want, &wrong_type, HardwareMatch::Shape),
            vec!["body: $.printer[0].version expected number, got string".to_string()]
        );

        let missing_key = fixture(&[TAG_HARDWARE], &headers, "{\"printer\":[{\"name\":\"B\"}]}");
        assert_eq!(
            differences(&want, &missing_key, HardwareMatch::Shape),
            vec!["body: missing key $.printer[0].version".to_string()]
        );
    }

    #[test]
    fn an_empty_device_list_does_not_match_a_recorded_device() {
        let want = fixture(&[TAG_HARDWARE], &[], "{\"printer\":[{\"name\":\"A\"}]}");
        let got = fixture(&[TAG_HARDWARE], &[], "{\"printer\":[]}");
        assert_eq!(
            differences(&want, &got, HardwareMatch::Shape),
            vec!["body: $.printer expected at least one element, got none".to_string()]
        );
    }

    #[test]
    fn hardware_text_is_compared_by_layout() {
        let description = "Device: \n\tName: Model A (SERIAL0001)\n\tType: printer";
        let want = fixture(&[TAG_HARDWARE], &[], description);
        let other_printer = fixture(&[TAG_HARDWARE], &[], "Device: \n\tName: Model B (SERIAL0002)\n\tType: printer");
        assert!(differences(&want, &other_printer, HardwareMatch::Shape).is_empty());
        let garbage = fixture(&[TAG_HARDWARE], &[], "totally different garbage");
        assert!(!differences(&want, &garbage, HardwareMatch::Shape).is_empty());

        let status = "\u{2}030,0,0,1241,000\u{3}\r\n\u{2}1234,0\u{3}\r\n";
        let want = fixture(&[TAG_HARDWARE], &[], status);
        let other_values = fixture(&[TAG_HARDWARE], &[], "\u{2}014,1,0,0812,001\u{3}\r\n\u{2}0000,1\u{3}\r\n");
        assert!(differences(&want, &other_values, HardwareMatch::Shape).is_empty());
        let fewer_fields = fixture(&[TAG_HARDWARE], &[], "\u{2}030,0,0,1241\u{3}\r\n\u{2}1234,0\u{3}\r\n");
        assert!(!differences(&want, &fewer_fields, HardwareMatch::Shape).is_empty());
        let unframed = fixture(&[TAG_HARDWARE], &[], "030,0,0,1241,000\r\n1234,0\r\n");
        assert!(!differences(&want, &unframed, HardwareMatch::Shape).is_empty());
    }

    #[test]
    fn timing_cases_accept_repeated_answers_but_not_other_layouts() {
        let tags = [TAG_HARDWARE, TAG_TIMING];
        let one = "\u{2}030,0,0,1241\u{3}\r\n\u{2}1234,0\u{3}\r\n";
        let want = fixture(&tags, &[("Content-Length", "20")], one);
        let twice = fixture(&tags, &[("Content-Length", "40")], &format!("{one}{one}"));
        for mode in [HardwareMatch::Shape, HardwareMatch::Exact] {
            assert!(differences(&want, &twice, mode).is_empty());
            let empty = fixture(&tags, &[("Content-Length", "0")], "");
            assert!(!differences(&want, &empty, mode).is_empty());
            let garbage = fixture(&tags, &[("Content-Length", "7")], "garbage");
            assert!(!differences(&want, &garbage, mode).is_empty());
            let unframed = fixture(&tags, &[("Content-Length", "9")], "030,0,0,1241\r\n");
            assert!(!differences(&want, &unframed, mode).is_empty());
            for wrong in [
                "\n",
                "\n\n\n",
                "\r\n",
                "\u{2}1234,0\u{3}\r\n",
                "\u{2}1234,0\u{3}\r\n\u{2}1234,0\u{3}\r\n",
                "\u{2}030,0,0,1241\u{3}\r\n",
                "\u{2}1234,0\u{3}\r\n\u{2}030,0,0,1241\u{3}\r\n",
                "\u{2}030,0,0,1241\u{3}\r\n\u{2}1234,0\u{3}\r\n\u{2}030,0,0,1241\u{3}\r\n",
                "\u{2}030,0,0,1241\u{3}\r\n\u{2}1234,0\u{3}",
            ] {
                let got = fixture(&tags, &[], wrong);
                assert!(!differences(&want, &got, mode).is_empty(), "{wrong:?} passed");
            }
        }
    }

    #[test]
    fn a_dropped_field_fails_even_if_another_line_has_that_many_fields() {
        let tags = [TAG_HARDWARE, TAG_TIMING];
        let want = fixture(&tags, &[], "\u{2}1,2,3\u{3}\r\n\u{2}1,2\u{3}\r\n");
        let got = fixture(&tags, &[], "\u{2}1,2\u{3}\r\n\u{2}1,2\u{3}\r\n");
        assert!(!differences(&want, &got, HardwareMatch::Shape).is_empty());
    }

    #[test]
    fn a_recording_with_two_answers_accepts_one() {
        let tags = [TAG_HARDWARE, TAG_TIMING];
        let one = "\u{2}030,0\u{3}\r\n\u{2}1234,0\u{3}\r\n";
        let want = fixture(&tags, &[], &format!("{one}{one}"));
        let got = fixture(&tags, &[], one);
        assert!(differences(&want, &got, HardwareMatch::Shape).is_empty());
    }

    #[test]
    fn text_is_never_matched_by_binary_data() {
        let want = fixture(&[TAG_HARDWARE], &[], "Device: \n\tName: Model A");
        let mut got = want.clone();
        got.response.as_mut().unwrap().body = Body::from_bytes(&[0xff, 0xfe, 0xfd, 0xfc]);
        for mode in [HardwareMatch::Shape, HardwareMatch::Exact] {
            assert!(!differences(&want, &got, mode).is_empty());
            assert!(!differences(&got, &want, mode).is_empty());
        }
    }

    #[test]
    fn exact_matching_compares_hardware_values() {
        let want = fixture(&[TAG_HARDWARE], &[], "{\"printer\":[{\"name\":\"A\"}]}");
        let got = fixture(&[TAG_HARDWARE], &[], "{\"printer\":[{\"name\":\"B\"}]}");
        assert!(differences(&want, &got, HardwareMatch::Shape).is_empty());
        assert!(!differences(&want, &got, HardwareMatch::Exact).is_empty());
    }

    #[test]
    fn a_transport_error_is_a_difference() {
        let want = fixture(&[], &[], "");
        let mut got = want.clone();
        got.outcome = OUTCOME_TRANSPORT_ERROR.to_string();
        got.response = None;
        got.error = Some("connection reset".to_string());
        assert_eq!(
            differences(&want, &got, HardwareMatch::Shape),
            vec!["transport error: connection reset".to_string()]
        );
    }

    #[test]
    fn finds_serials_that_survive_scrubbing() {
        let mut scrubber = Scrubber::default();
        scrubber.learn(UID);
        let clean = fixture(&[], &[], "nothing here");
        assert!(scrubber.leaks(&clean).is_empty());

        let in_header = fixture(&[], &[("X-Device", "ABC123XYZ")], "");
        assert_eq!(scrubber.leaks(&scrubber.scrub(&in_header)), vec!["ABC123XYZ".to_string()]);

        let mut in_binary = fixture(&[], &[], "");
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend_from_slice(b"ABC123XYZ");
        in_binary.request.body = Body::from_bytes(&bytes);
        assert_eq!(scrubber.leaks(&scrubber.scrub(&in_binary)), vec!["ABC123XYZ".to_string()]);
    }

    #[test]
    fn a_serial_too_short_to_replace_is_reported_instead() {
        let mut scrubber = Scrubber::default();
        let text = "usb#vid_0a5f&pid_0185#1#bus_001#addr_007#model_Example 1";
        scrubber.learn(text);
        let recorded = fixture(&[], &[], text);
        let scrubbed = scrubber.scrub(&recorded);
        assert!(format!("{:?}", scrubbed.response.as_ref().unwrap().body).contains("model_Example 1"));
        assert_eq!(scrubber.leaks(&scrubbed), vec!["1".to_string()]);
    }

    #[test]
    fn a_timeout_is_not_a_response() {
        let want = fixture(&[], &[], "");
        let mut got = want.clone();
        got.outcome = OUTCOME_TIMEOUT.to_string();
        got.response = None;
        assert_eq!(differences(&want, &got, HardwareMatch::Shape).len(), 1);
    }
}
