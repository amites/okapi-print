//! The checks that keep arbitrary websites away from the service, exercised
//! over real sockets.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use conformance::http::{self, header_value, Outcome, RawRequest, RawResponse, Target};
use label_print_bridge::devices::NoDevices;

mod common;
use common::{start, start_asking};
use label_print_bridge::approval::{Answer, Prompter};

const ALLOWED: &str = "https://app.example.test";
const NOT_ALLOWED: &str = "https://other.example.test";
const TIMEOUT: Duration = Duration::from_secs(10);
const ALLOW_ORIGIN: &str = "access-control-allow-origin";

fn request(method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> RawRequest {
    RawRequest {
        method: method.to_string(),
        path: path.to_string(),
        headers: headers.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect(),
        body: body.to_vec(),
    }
}

async fn send(target: &Target, request: RawRequest) -> RawResponse {
    let target = target.clone();
    let outcome = tokio::task::spawn_blocking(move || http::send(&target, &request, TIMEOUT))
        .await
        .unwrap()
        .unwrap();
    match outcome {
        Outcome::Response(response) => response,
        Outcome::TimedOut => panic!("no response"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn websites_are_refused_unless_allowed() {
    let (running, data_dir) = start("protection-origin", &[ALLOWED], Arc::new(NoDevices)).await;
    let target = Target::parse(&format!("http://{}", running.http)).unwrap();

    for path in ["/available", "/default", "/config"] {
        let refused = send(&target, request("GET", path, &[("Origin", NOT_ALLOWED)], b"")).await;
        assert_eq!(refused.status, 403, "{path}");
        assert_eq!(header_value(&refused.headers, ALLOW_ORIGIN), None, "{path}");
    }
    for path in ["/write", "/read", "/convert"] {
        let refused = send(&target, request("POST", path, &[("Origin", NOT_ALLOWED)], b"{}")).await;
        assert_eq!(refused.status, 403, "{path}");
    }
    let null_origin = send(&target, request("GET", "/available", &[("Origin", "null")], b"")).await;
    assert_eq!(null_origin.status, 403);

    let allowed = send(&target, request("GET", "/available", &[("Origin", ALLOWED)], b"")).await;
    assert_eq!(allowed.status, 200);
    assert_eq!(header_value(&allowed.headers, ALLOW_ORIGIN), Some(ALLOWED));

    let local = send(&target, request("GET", "/available", &[], b"")).await;
    assert_eq!(local.status, 200);
    assert_eq!(header_value(&local.headers, ALLOW_ORIGIN), Some("null"));

    running.stop();
    let _ = std::fs::remove_dir_all(data_dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn preflights_are_answered_for_allowed_websites_only() {
    let (running, data_dir) = start("protection-preflight", &[ALLOWED], Arc::new(NoDevices)).await;
    let target = Target::parse(&format!("http://{}", running.http)).unwrap();
    let refused = send(&target, request("OPTIONS", "/write", &[("Origin", NOT_ALLOWED)], b"")).await;
    assert_eq!(refused.status, 403);
    assert_eq!(header_value(&refused.headers, ALLOW_ORIGIN), None);
    let allowed = send(&target, request("OPTIONS", "/write", &[("Origin", ALLOWED)], b"")).await;
    assert_eq!(allowed.status, 200);
    running.stop();
    let _ = std::fs::remove_dir_all(data_dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn cross_site_requests_without_an_origin_are_refused() {
    let (running, data_dir) = start("protection-fetch-site", &[ALLOWED], Arc::new(NoDevices)).await;
    let target = Target::parse(&format!("http://{}", running.http)).unwrap();
    let image_tag = send(&target, request("GET", "/available", &[("Sec-Fetch-Site", "cross-site")], b"")).await;
    assert_eq!(image_tag.status, 403);
    let typed = send(&target, request("GET", "/config", &[("Sec-Fetch-Site", "none")], b"")).await;
    assert_eq!(typed.status, 200);
    running.stop();
    let _ = std::fs::remove_dir_all(data_dir);
}

/// Answers every question the same way and counts them.
struct Always(Option<Answer>, AtomicUsize);

impl Prompter for Always {
    fn ask(&self, _origin: &str) -> Option<Answer> {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_website_the_user_allows_is_served_and_remembered_across_restarts() {
    let asked = Arc::new(Always(Some(Answer::Allow), AtomicUsize::new(0)));
    let (running, data_dir) = start_asking("protection-ask-allow", &[], Arc::new(NoDevices), asked.clone()).await;
    for base in [format!("http://{}", running.http), format!("https://{}", running.https)] {
        let target = Target::parse(&base).unwrap();
        let served = send(&target, request("GET", "/available", &[("Origin", NOT_ALLOWED)], b"")).await;
        assert_eq!(served.status, 200, "{base}");
        assert_eq!(header_value(&served.headers, ALLOW_ORIGIN), Some(NOT_ALLOWED), "{base}");
        let preflight = send(&target, request("OPTIONS", "/write", &[("Origin", NOT_ALLOWED)], b"")).await;
        assert_eq!(preflight.status, 200, "{base}");
    }
    assert_eq!(asked.1.load(Ordering::SeqCst), 1);
    running.stop();

    // Started again on the same folder with nobody to ask.
    let config = label_print_bridge::Config {
        http_port: 0,
        https_port: 0,
        data_dir: data_dir.clone(),
        allowed_origins: Vec::new(),
        prompter: Arc::new(label_print_bridge::approval::NoPrompter),
    };
    let again = label_print_bridge::start(config, Arc::new(NoDevices)).await.unwrap();
    let target = Target::parse(&format!("http://{}", again.http)).unwrap();
    let served = send(&target, request("GET", "/available", &[("Origin", NOT_ALLOWED)], b"")).await;
    assert_eq!(served.status, 200);
    let other = send(&target, request("GET", "/available", &[("Origin", ALLOWED)], b"")).await;
    assert_eq!(other.status, 403);
    again.stop();
    let _ = std::fs::remove_dir_all(data_dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_website_the_user_blocks_or_ignores_is_refused() {
    for (name, answer) in [("protection-ask-block", Some(Answer::Block)), ("protection-ask-ignore", None)] {
        let asked = Arc::new(Always(answer, AtomicUsize::new(0)));
        let (running, data_dir) = start_asking(name, &[], Arc::new(NoDevices), asked.clone()).await;
        let target = Target::parse(&format!("http://{}", running.http)).unwrap();
        for _ in 0..3 {
            let refused = send(&target, request("POST", "/write", &[("Origin", NOT_ALLOWED)], b"{}")).await;
            assert_eq!(refused.status, 403, "{name}");
            assert_eq!(header_value(&refused.headers, ALLOW_ORIGIN), None, "{name}");
        }
        assert_eq!(asked.1.load(Ordering::SeqCst), 1, "{name}");
        running.stop();
        let _ = std::fs::remove_dir_all(data_dir);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_is_never_asked_about_things_that_are_not_websites() {
    let asked = Arc::new(Always(Some(Answer::Allow), AtomicUsize::new(0)));
    let (running, data_dir) = start_asking("protection-ask-odd", &[], Arc::new(NoDevices), asked.clone()).await;
    let target = Target::parse(&format!("http://{}", running.http)).unwrap();
    for origin in ["null", "file://", "chrome-extension://abcdefgh", "https://a.example.test/x", "https://u@a.example.test"] {
        let refused = send(&target, request("GET", "/available", &[("Origin", origin)], b"")).await;
        assert_eq!(refused.status, 403, "{origin}");
    }
    let foreign = request("GET", "/available", &[("Host", "evil.example.test"), ("Origin", NOT_ALLOWED)], b"");
    assert_eq!(send(&target, foreign).await.status, 403);
    let unnamed = send(&target, request("GET", "/available", &[("Sec-Fetch-Site", "cross-site")], b"")).await;
    assert_eq!(unnamed.status, 403);
    assert_eq!(asked.1.load(Ordering::SeqCst), 0);
    running.stop();
    let _ = std::fs::remove_dir_all(data_dir);
}

/// A client that starts an upload and never finishes it must not keep its
/// connection, or the service could be shut out by 64 of them.
#[tokio::test(flavor = "multi_thread")]
async fn stalled_uploads_are_cut_off() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (running, data_dir) = start("protection-stall", &[], Arc::new(NoDevices)).await;
    let mut stalled = Vec::new();
    for _ in 0..70 {
        let mut stream = tokio::net::TcpStream::connect(running.http).await.unwrap();
        stream
            .write_all(b"POST /write HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 10\r\n\r\n")
            .await
            .unwrap();
        stalled.push(stream);
    }
    // Every stalled connection is answered and closed within the limit.
    let mut first = stalled.remove(0);
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(25), first.read_to_string(&mut response))
        .await
        .expect("the stalled upload was never cut off")
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 408 "), "{response}");

    // And an ordinary request gets through afterwards.
    let target = Target::parse(&format!("http://{}", running.http)).unwrap();
    let after = send(&target, request("GET", "/config", &[], b"")).await;
    assert_eq!(after.status, 200);
    running.stop();
    let _ = std::fs::remove_dir_all(data_dir);
}

/// The raw client always sends the target as `Host`, so a foreign host name
/// is sent by hand.
#[tokio::test(flavor = "multi_thread")]
async fn requests_addressed_to_another_host_name_are_refused() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (running, data_dir) = start("protection-host", &[ALLOWED], Arc::new(NoDevices)).await;
    for (method, extra) in [("GET", ""), ("OPTIONS", ""), ("GET", "Origin: https://app.example.test\r\n")] {
        let mut stream = tokio::net::TcpStream::connect(running.http).await.unwrap();
        let text = format!("{method} /available HTTP/1.1\r\nHost: other.example.test\r\n{extra}Connection: close\r\n\r\n");
        stream.write_all(text.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 403 "), "{method}: {response}");
    }
    running.stop();
    let _ = std::fs::remove_dir_all(data_dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_uploads_are_refused() {
    let (running, data_dir) = start("protection-size", &[], Arc::new(NoDevices)).await;
    let target = Target::parse(&format!("http://{}", running.http)).unwrap();
    let big = vec![b'x'; 3 * 1024 * 1024];
    // Repeated, because a refusal sent before the upload was read used to
    // reach the client only some of the time.
    for _ in 0..12 {
        let response = send(&target, request("POST", "/convert", &[], &big)).await;
        assert_eq!(response.status, 413);
    }
    // The connection is still good for an ordinary request afterwards.
    let after = send(&target, request("GET", "/config", &[], b"")).await;
    assert_eq!(after.status, 200);
    running.stop();
    let _ = std::fs::remove_dir_all(data_dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_from_a_url_are_refused() {
    let (running, data_dir) = start("protection-url", &[], Arc::new(NoDevices)).await;
    let target = Target::parse(&format!("http://{}", running.http)).unwrap();
    let body = br#"{"device":{"uid":"none"},"url":"http://127.0.0.1:1/"}"#;
    let response = send(&target, request("POST", "/write", &[], body)).await;
    assert_eq!(response.status, 500);
    running.stop();
    let _ = std::fs::remove_dir_all(data_dir);
}

/// Clients that ask for a large answer and never read it must lose their
/// connections in the end, or 64 of them would shut everyone else out.
#[tokio::test(flavor = "multi_thread")]
async fn clients_that_never_read_are_dropped() {
    use tokio::io::AsyncWriteExt;
    let (running, data_dir) = start("protection-no-read", &[], Arc::new(NoDevices)).await;
    let mut silent = Vec::new();
    for _ in 0..70 {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(4096).unwrap();
        let mut stream = socket.connect(running.http).await.unwrap();
        // Many pipelined requests, so the answers overflow the small buffer.
        let requests = "GET /config HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".repeat(2000);
        let _ = stream.write_all(requests.as_bytes()).await;
        silent.push(stream);
    }
    let target = Target::parse(&format!("http://{}", running.http)).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(75);
    loop {
        let probe = target.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            http::send(&probe, &request("GET", "/config", &[], b""), Duration::from_secs(5))
        })
        .await
        .unwrap();
        if matches!(outcome, Ok(Outcome::Response(ref response)) if response.status == 200) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "the service never recovered");
    }
    drop(silent);
    running.stop();
    let _ = std::fs::remove_dir_all(data_dir);
}
