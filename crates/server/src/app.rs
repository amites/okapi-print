//! Request handling: one function per endpoint of the protocol.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::header::CONTENT_TYPE;
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{json, Map, Value};
use tokio::sync::Semaphore;

use crate::convert::{self, ConvertError};
use crate::devices::{Device, DeviceError, DeviceProvider, DEVICE_TYPE_PRINTER};
use crate::approval::Approvals;
use crate::origin::{Decision, OriginPolicy};
use crate::wire::{self, AllowOrigin, Body};

const PATH_AVAILABLE: &str = "/available";
const PATH_DEFAULT: &str = "/default";
const PATH_CONFIG: &str = "/config";
const PATH_WRITE: &str = "/write";
const PATH_READ: &str = "/read";
const PATH_CONVERT: &str = "/convert";
const QUERY_TYPE: &str = "type";

const FIELD_JSON: &str = "json";
const FIELD_BLOB: &str = "blob";
const KEY_DEVICE: &str = "device";
const KEY_UID: &str = "uid";
const KEY_DATA: &str = "data";
const KEY_URL: &str = "url";
const KEY_OPTIONS: &str = "options";
const KEY_FROM_FORMAT: &str = "fromFormat";
const KEY_TO_FORMAT: &str = "toFormat";
const KEY_ACTION: &str = "action";
const KEY_FEATURE_KEY: &str = "featureKey";
const ACTION_RETURN: &str = "return";
const MULTIPART_PREFIX: &str = "multipart/";

/// The reference service documents a 2 MB upload limit; the extra allows for
/// form framing around a file of that size.
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024 + 64 * 1024;
/// An upload over the limit is still read to its end, up to this much, so the
/// client is listening when the refusal is sent. Past this the connection is
/// simply closed.
const MAX_DISCARDED_BYTES: usize = 16 * 1024 * 1024;

// The reference service's own wording, which clients may show to users.
const WRITE_FAILED_PREFIX: &str = "Failed to write to device: ";
const WRITE_FAILED_NO_DEVICE: &str = "Failed to write to device: null";
const UNAUTHORIZED_DEVICE: &str = "Unauthorized device detected";
const PDF_NEEDS_KEY: &str =
    "The format conversion attempted requires a licensing key and none was provided.";
const NO_MESSAGE: &str = "";

/// How long a client may take to send a request body. Without a limit, a web
/// page could hold every connection open by never finishing an upload.
const BODY_TIMEOUT: Duration = Duration::from_secs(15);
/// Images converted at once. Each conversion holds a whole image in memory.
pub const MAX_CONVERSIONS: usize = 2;
/// How long a conversion request waits for its turn.
const CONVERSION_QUEUE_TIMEOUT: Duration = Duration::from_secs(10);

// Wording for situations the reference service does not have.
const URL_NOT_SUPPORTED: &str = "sending from a URL is not supported";
const PDF_NOT_SUPPORTED: &str = "PDF conversion is not supported.";
const ACTION_NOT_SUPPORTED: &str = "Only the \"return\" action is supported.";
const HOST_REFUSED: &str = "This service only answers requests addressed to this computer.";
const ORIGIN_REFUSED: &str = "This website has not been allowed to use the printing service.";
const BODY_TOO_LARGE: &str = "The upload is larger than this service accepts.";
const BODY_TOO_SLOW: &str = "The upload took too long.";
const BODY_BROKEN: &str = "The upload was cut short.";
const CONVERSIONS_BUSY: &str = "Too many images are being converted. Try again shortly.";

// What this service reports about itself. Clients written for the reference
// service read these, so they describe the protocol level implemented, not
// this program's own version.
const PROTOCOL_VERSION: &str = "1.3.2.489";
const PROTOCOL_API_LEVEL: u64 = 5;
const PROTOCOL_BUILD_NUMBER: u64 = 489;
const PLATFORM_MACOS: &str = "macos";
const PLATFORM_WINDOWS: &str = "windows";
const PLATFORM_LINUX: &str = "linux";

pub struct AppState {
    pub devices: Arc<dyn DeviceProvider>,
    pub origins: OriginPolicy,
    pub approvals: Arc<Approvals>,
    pub conversions: Arc<Semaphore>,
}

impl AppState {
    pub fn new(devices: Arc<dyn DeviceProvider>, origins: OriginPolicy, approvals: Arc<Approvals>) -> AppState {
        AppState {
            devices,
            origins,
            approvals,
            conversions: Arc::new(Semaphore::new(MAX_CONVERSIONS)),
        }
    }
}

fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => PLATFORM_MACOS,
        "windows" => PLATFORM_WINDOWS,
        _ => PLATFORM_LINUX,
    }
}

pub fn configuration() -> Value {
    let targets: Vec<Value> = convert::TARGET_FORMATS.iter().map(|t| json!(t)).collect();
    let conversions: Map<String, Value> = convert::SOURCE_FORMATS
        .iter()
        .map(|source| (source.to_string(), Value::Array(targets.clone())))
        .collect();
    json!({
        "application": {
            "supportedConversions": conversions,
            "version": PROTOCOL_VERSION,
            "apiLevel": PROTOCOL_API_LEVEL,
            "buildNumber": PROTOCOL_BUILD_NUMBER,
            "platform": platform(),
        }
    })
}

fn query_value<'a>(query: Option<&'a str>, key: &str) -> Option<&'a str> {
    query?
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(name, _)| *name == key)
        .map(|(_, value)| value)
}

pub async fn handle(
    state: Arc<AppState>,
    request: Request<Incoming>,
) -> Result<Response<Body>, Infallible> {
    let origin = match state.origins.decide(request.headers()) {
        Decision::ForeignHost => return Ok(wire::refused(StatusCode::FORBIDDEN, HOST_REFUSED)),
        Decision::UnknownOrigin => return Ok(wire::refused(StatusCode::FORBIDDEN, ORIGIN_REFUSED)),
        Decision::Allow(Some(origin)) => AllowOrigin(origin),
        Decision::Allow(None) => AllowOrigin::none_named(),
        // Held here while the user is asked, the first time a website calls.
        Decision::Unlisted(origin) if state.approvals.allows(&origin).await => AllowOrigin(origin),
        Decision::Unlisted(_) => return Ok(wire::refused(StatusCode::FORBIDDEN, ORIGIN_REFUSED)),
    };
    if request.method() == Method::OPTIONS {
        return Ok(wire::preflight());
    }

    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let reads = method == Method::GET || method == Method::HEAD;
    let response = match path.as_str() {
        PATH_AVAILABLE if reads => {
            let (state, origin) = (state.clone(), origin.clone());
            with_devices(&origin.clone(), move || available(&state, &origin)).await
        }
        PATH_DEFAULT if reads => {
            let device_type = query_value(request.uri().query(), QUERY_TYPE).map(str::to_string);
            let (state, origin) = (state.clone(), origin.clone());
            with_devices(&origin.clone(), move || default_device(&state, &origin, device_type.as_deref())).await
        }
        PATH_CONFIG if reads => wire::ok(&origin, Some(wire::TYPE_PLAIN), configuration().to_string()),
        PATH_WRITE | PATH_READ | PATH_CONVERT if method == Method::POST => {
            let content_type = request
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string();
            match tokio::time::timeout(BODY_TIMEOUT, read_body(request.into_body())).await {
                Ok(Ok(body)) => {
                    match path.as_str() {
                        PATH_WRITE => write(&state, &origin, &content_type, body).await,
                        PATH_READ => {
                            let (state, reply_to) = (state.clone(), origin.clone());
                            with_devices(&origin, move || read(&state, &reply_to, &body)).await
                        }
                        _ => convert_image(&state, &origin, &content_type, body).await,
                    }
                }
                Ok(Err(BodyError::TooLarge)) => wire::refused(StatusCode::PAYLOAD_TOO_LARGE, BODY_TOO_LARGE),
                Ok(Err(BodyError::FarTooLarge)) => {
                    wire::refused_and_closed(StatusCode::PAYLOAD_TOO_LARGE, BODY_TOO_LARGE)
                }
                Ok(Err(BodyError::Broken)) => wire::refused_and_closed(StatusCode::BAD_REQUEST, BODY_BROKEN),
                Err(_) => wire::refused_and_closed(StatusCode::REQUEST_TIMEOUT, BODY_TOO_SLOW),
            }
        }
        _ => wire::not_found(),
    };
    Ok(if method == Method::HEAD {
        wire::without_body(response)
    } else {
        response
    })
}

/// Runs work that talks to a printer. Listing, writing and reading all wait
/// on the device, so they are kept off the threads that serve the network.
async fn with_devices(
    origin: &AllowOrigin,
    work: impl FnOnce() -> Response<Body> + Send + 'static,
) -> Response<Body> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|_| wire::failure(origin, NO_MESSAGE))
}

enum BodyError {
    /// Over the limit, and read to its end.
    TooLarge,
    /// So far over the limit that reading stopped.
    FarTooLarge,
    /// The client stopped sending, or sent something malformed.
    Broken,
}

/// Reads a request body, keeping at most [`MAX_BODY_BYTES`] of it.
async fn read_body(mut body: Incoming) -> Result<Bytes, BodyError> {
    let mut kept = Vec::new();
    let mut total = 0usize;
    while let Some(frame) = body.frame().await {
        let Ok(chunk) = frame.map_err(|_| BodyError::Broken)?.into_data() else {
            continue;
        };
        total += chunk.len();
        if total > MAX_DISCARDED_BYTES {
            return Err(BodyError::FarTooLarge);
        }
        if total <= MAX_BODY_BYTES {
            kept.extend_from_slice(&chunk);
        }
    }
    if total > MAX_BODY_BYTES {
        Err(BodyError::TooLarge)
    } else {
        Ok(Bytes::from(kept))
    }
}

fn available(state: &AppState, origin: &AllowOrigin) -> Response<Body> {
    // Printers are always listed, even when there are none.
    let mut by_type: Vec<(String, Vec<Value>)> = vec![(DEVICE_TYPE_PRINTER.to_string(), Vec::new())];
    for device in state.devices.devices() {
        match by_type.iter_mut().find(|(device_type, _)| *device_type == device.device_type) {
            Some((_, list)) => list.push(device.to_json()),
            None => by_type.push((device.device_type.clone(), vec![device.to_json()])),
        }
    }
    let body: Map<String, Value> = by_type
        .into_iter()
        .map(|(device_type, list)| (device_type, Value::Array(list)))
        .collect();
    wire::ok(origin, Some(wire::TYPE_PLAIN), Value::Object(body).to_string())
}

fn default_device(state: &AppState, origin: &AllowOrigin, device_type: Option<&str>) -> Response<Body> {
    let body = match device_type {
        Some(device_type) => state
            .devices
            .default_device(device_type)
            .map(|device| device.to_json())
            .unwrap_or_else(|| json!({}))
            .to_string(),
        None => state
            .devices
            .default_device(DEVICE_TYPE_PRINTER)
            .map(|device| device.to_text())
            .unwrap_or_default(),
    };
    wire::ok(origin, Some(wire::TYPE_PLAIN), body)
}

/// The two parts of a form upload: the JSON description and the file.
struct Form {
    json: Value,
    blob: Bytes,
}

async fn parse_form(content_type: &str, body: Bytes) -> Option<Form> {
    let boundary = multer::parse_boundary(content_type).ok()?;
    let stream = futures_util::stream::once(async move { Ok::<Bytes, Infallible>(body) });
    let mut multipart = multer::Multipart::new(stream, boundary);
    let (mut json, mut blob) = (None, None);
    while let Some(field) = multipart.next_field().await.ok()? {
        match field.name() {
            Some(FIELD_JSON) => json = serde_json::from_slice(&field.bytes().await.ok()?).ok(),
            Some(FIELD_BLOB) => blob = Some(field.bytes().await.ok()?),
            _ => {}
        }
    }
    Some(Form { json: json?, blob: blob? })
}

/// Finds the connected device a request refers to. Only devices this service
/// listed itself are accepted, whatever else the request claims about them.
fn requested_device(state: &AppState, request: &Value) -> Result<Device, &'static str> {
    let uid = request
        .get(KEY_DEVICE)
        .and_then(|device| device.get(KEY_UID))
        .and_then(Value::as_str)
        .ok_or(NO_MESSAGE)?;
    state
        .devices
        .devices()
        .into_iter()
        .find(|device| device.uid == uid)
        .ok_or(UNAUTHORIZED_DEVICE)
}

async fn write(
    state: &Arc<AppState>,
    origin: &AllowOrigin,
    content_type: &str,
    body: Bytes,
) -> Response<Body> {
    let (request, data) = if content_type.starts_with(MULTIPART_PREFIX) {
        match parse_form(content_type, body).await {
            Some(form) => (form.json, Some(form.blob)),
            None => return wire::failure(origin, WRITE_FAILED_NO_DEVICE),
        }
    } else {
        match serde_json::from_slice::<Value>(&body) {
            Ok(request) => (request, None),
            Err(_) => return wire::failure(origin, WRITE_FAILED_NO_DEVICE),
        }
    };
    let (state, reply_to) = (state.clone(), origin.clone());
    with_devices(origin, move || write_to_device(&state, &reply_to, &request, data)).await
}

fn write_to_device(
    state: &AppState,
    origin: &AllowOrigin,
    request: &Value,
    data: Option<Bytes>,
) -> Response<Body> {
    let device = match requested_device(state, request) {
        Ok(device) => device,
        Err(NO_MESSAGE) => return wire::failure(origin, WRITE_FAILED_NO_DEVICE),
        Err(reason) => return wire::failure(origin, &format!("{WRITE_FAILED_PREFIX}{reason}")),
    };
    if request.get(KEY_URL).is_some() {
        // Fetching an address chosen by a web page would let that page reach
        // anything this computer can.
        return wire::failure(origin, &format!("{WRITE_FAILED_PREFIX}{URL_NOT_SUPPORTED}"));
    }
    let data = match data {
        Some(blob) => blob,
        None => match request.get(KEY_DATA).and_then(Value::as_str) {
            Some(text) => Bytes::copy_from_slice(text.as_bytes()),
            None => return wire::failure(origin, WRITE_FAILED_NO_DEVICE),
        },
    };
    match state.devices.write(&device, &data) {
        Ok(()) => wire::ok(origin, None, json!({}).to_string()),
        Err(DeviceError::Io(reason)) => wire::failure(origin, &format!("{WRITE_FAILED_PREFIX}{reason}")),
    }
}

fn read(state: &AppState, origin: &AllowOrigin, body: &[u8]) -> Response<Body> {
    let Ok(request) = serde_json::from_slice::<Value>(body) else {
        return wire::failure(origin, NO_MESSAGE);
    };
    let device = match requested_device(state, &request) {
        Ok(device) => device,
        Err(reason) => return wire::failure(origin, reason),
    };
    match state.devices.read(&device) {
        Ok(data) => wire::ok(origin, None, data),
        Err(DeviceError::Io(reason)) => wire::failure(origin, &reason),
    }
}

fn option<'a>(options: Option<&'a Value>, key: &str) -> Option<&'a str> {
    options?.get(key)?.as_str()
}

async fn convert_image(
    state: &AppState,
    origin: &AllowOrigin,
    content_type: &str,
    body: Bytes,
) -> Response<Body> {
    let Some(form) = parse_form(content_type, body).await else {
        return wire::failure(origin, NO_MESSAGE);
    };
    let options = form.json.get(KEY_OPTIONS);
    let from = option(options, KEY_FROM_FORMAT).unwrap_or_default().to_ascii_lowercase();
    let to = option(options, KEY_TO_FORMAT).unwrap_or(convert::FORMAT_ZPL).to_ascii_lowercase();
    let json_ok = |body: Value, leading_type: &str| {
        wire::ok_as(origin, leading_type, Some(wire::TYPE_JSON), body.to_string())
    };

    // Asking for no conversion, or for one the service does not list, is
    // answered with an empty result, not an error.
    let listed = convert::SOURCE_FORMATS.contains(&from.as_str())
        && convert::TARGET_FORMATS.contains(&to.as_str());
    if to == convert::FORMAT_NONE || !listed {
        return json_ok(convert::result(0, 0, None), wire::TYPE_HTML);
    }
    if from == convert::FORMAT_PDF {
        let has_key = option(options, KEY_FEATURE_KEY).is_some_and(|key| !key.is_empty());
        return wire::failure(origin, if has_key { PDF_NOT_SUPPORTED } else { PDF_NEEDS_KEY });
    }
    if option(options, KEY_ACTION).unwrap_or(ACTION_RETURN) != ACTION_RETURN {
        return wire::failure(origin, ACTION_NOT_SUPPORTED);
    }
    let Some(format) = convert::image_format(&from) else {
        return wire::failure(origin, NO_MESSAGE);
    };

    // Decoding and dithering are CPU work, so they run off the network
    // threads, and only a few at a time. The permit travels with the work: a
    // client that gives up does not free a slot that is still in use.
    let waiting = state.conversions.clone().acquire_owned();
    let Ok(Ok(permit)) = tokio::time::timeout(CONVERSION_QUEUE_TIMEOUT, waiting).await else {
        return wire::refused(StatusCode::SERVICE_UNAVAILABLE, CONVERSIONS_BUSY);
    };
    let target = to.clone();
    let converted = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        convert::convert(&form.blob, format, &target)
    })
    .await;
    match converted {
        Ok(Ok(result)) => {
            let leading_type = if to == convert::FORMAT_CPCL {
                wire::TYPE_HTML_UTF8
            } else {
                wire::TYPE_HTML
            };
            json_ok(result, leading_type)
        }
        Ok(Err(ConvertError::UnreadableImage | ConvertError::TooLarge)) | Err(_) => {
            wire::failure(origin, NO_MESSAGE)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_matches_the_reference_byte_for_byte() {
        let expected = r#"{"application":{"supportedConversions":{"jpg":["cpcl","zpl","kpl"],"tif":["cpcl","zpl","kpl"],"pdf":["cpcl","zpl","kpl"],"bmp":["cpcl","zpl","kpl"],"pcx":["cpcl","zpl","kpl"],"gif":["cpcl","zpl","kpl"],"png":["cpcl","zpl","kpl"],"jpeg":["cpcl","zpl","kpl"]},"version":"1.3.2.489","apiLevel":5,"buildNumber":489,"platform":"PLATFORM"}}"#
            .replace("PLATFORM", platform());
        assert_eq!(configuration().to_string(), expected);
    }

    #[test]
    fn reads_query_values() {
        assert_eq!(query_value(Some("type=printer"), QUERY_TYPE), Some("printer"));
        assert_eq!(query_value(Some("a=b&type=x"), QUERY_TYPE), Some("x"));
        assert_eq!(query_value(Some("types=printer"), QUERY_TYPE), None);
        assert_eq!(query_value(None, QUERY_TYPE), None);
    }
}
