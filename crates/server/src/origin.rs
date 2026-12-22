//! Decides which requests may use the service at all.
//!
//! Any web page can make a browser send requests to a port on this machine,
//! so a local printing service is reachable by every site the user visits.
//! Two checks keep that from mattering:
//!
//! - `Host` must name this machine by a loopback name. A page that points its
//!   own domain at 127.0.0.1 (DNS rebinding) sends that domain as `Host`.
//! - A request that names an `Origin` must come from an origin the user has
//!   allowed, either when starting the service or in the dialog that asks
//!   about a website the first time it calls (see `approval.rs`).
//!
//! A request without `Origin` normally comes from a program on this machine
//! and is allowed, as the reference service does. Browsers leave `Origin` off
//! some requests a page can trigger on another site (an image tag, a link),
//! but they label those with `Sec-Fetch-Site`, so a request labelled as coming
//! from another site is refused as well.

use std::collections::BTreeSet;

use hyper::header::{HeaderMap, HOST, ORIGIN};

const LOOPBACK_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];
const HEADER_FETCH_SITE: &str = "sec-fetch-site";
/// `Sec-Fetch-Site` values for a request that did not start on another site:
/// the user typed the address, or the page belongs to this service.
const FETCH_SITES_FROM_HERE: [&str; 2] = ["none", "same-origin"];
const SCHEMES: [&str; 2] = ["http://", "https://"];
/// The longest host name the domain name system allows.
const MAX_HOST_LENGTH: usize = 253;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Allowed; a request from a web page carries its origin.
    Allow(Option<String>),
    /// `Host` does not name this machine.
    ForeignHost,
    /// A website that was not named when the service started; the user's
    /// saved answers decide, or the user is asked. Holds the origin as sent.
    Unlisted(String),
    /// Not a request to ask the user about: no usable website address.
    UnknownOrigin,
}

#[derive(Debug, Clone, Default)]
pub struct OriginPolicy {
    allowed: BTreeSet<String>,
}

impl OriginPolicy {
    pub fn new(allowed: impl IntoIterator<Item = String>) -> OriginPolicy {
        OriginPolicy {
            allowed: allowed.into_iter().map(|origin| normalize(&origin)).collect(),
        }
    }

    pub fn decide(&self, headers: &HeaderMap) -> Decision {
        if !names_this_machine(headers) {
            return Decision::ForeignHost;
        }
        let mut origins = headers.get_all(ORIGIN).iter();
        match (origins.next(), origins.next()) {
            (None, _) if started_on_another_site(headers) => Decision::UnknownOrigin,
            (None, _) => Decision::Allow(None),
            (Some(origin), None) => match origin.to_str() {
                Ok(origin) if self.allowed.contains(&normalize(origin)) => {
                    Decision::Allow(Some(origin.to_string()))
                }
                Ok(origin) if is_website(&normalize(origin)) => Decision::Unlisted(origin.to_string()),
                _ => Decision::UnknownOrigin,
            },
            // More than one Origin header is never sent by a browser.
            (Some(_), Some(_)) => Decision::UnknownOrigin,
        }
    }
}

fn started_on_another_site(headers: &HeaderMap) -> bool {
    headers.get_all(HEADER_FETCH_SITE).iter().any(|site| {
        !site
            .to_str()
            .is_ok_and(|site| FETCH_SITES_FROM_HERE.iter().any(|here| site.eq_ignore_ascii_case(here)))
    })
}

/// Origins compare without regard to case or a trailing slash.
pub(crate) fn normalize(origin: &str) -> String {
    origin.trim().trim_end_matches('/').to_ascii_lowercase()
}

/// Whether a normalized origin is a plain website address: `http` or
/// `https`, a host name or address, and perhaps a port. Only such an origin
/// is ever shown to the user or saved, so nothing a page sends can put
/// other text in the dialog.
pub(crate) fn is_website(origin: &str) -> bool {
    let Some(rest) = SCHEMES.iter().find_map(|scheme| origin.strip_prefix(scheme)) else {
        return false;
    };
    let (host, port) = match rest.rfind(':') {
        Some(index) if !rest[index..].contains(']') => (&rest[..index], Some(&rest[index + 1..])),
        _ => (rest, None),
    };
    if port.is_some_and(|port| port.is_empty() || port.len() > 5 || port.parse::<u16>().is_err()) {
        return false;
    }
    if port.is_some_and(|port| !port.bytes().all(|b| b.is_ascii_digit())) {
        return false;
    }
    if host.is_empty() || host.len() > MAX_HOST_LENGTH {
        return false;
    }
    match host.strip_prefix('[').and_then(|inner| inner.strip_suffix(']')) {
        Some(address) => address.parse::<std::net::Ipv6Addr>().is_ok(),
        None => host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        }),
    }
}

fn names_this_machine(headers: &HeaderMap) -> bool {
    let mut hosts = headers.get_all(HOST).iter();
    let (Some(host), None) = (hosts.next(), hosts.next()) else {
        return false;
    };
    let Ok(host) = host.to_str() else {
        return false;
    };
    let name = match host.rfind(':') {
        // A colon inside brackets belongs to an IPv6 address, not a port.
        Some(index) if !host[index..].contains(']') => {
            let port = &host[index + 1..];
            if !port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().is_err() {
                return false;
            }
            &host[..index]
        }
        _ => host,
    };
    LOOPBACK_HOSTS.iter().any(|loopback| name.eq_ignore_ascii_case(loopback))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::header::HeaderValue;

    fn headers(host: Option<&str>, origins: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(host) = host {
            headers.insert(HOST, HeaderValue::from_str(host).unwrap());
        }
        for origin in origins {
            headers.append(ORIGIN, HeaderValue::from_str(origin).unwrap());
        }
        headers
    }

    fn policy() -> OriginPolicy {
        OriginPolicy::new(["https://app.example.test".to_string()])
    }

    #[test]
    fn local_programs_are_allowed() {
        for host in ["127.0.0.1:9100", "localhost:9101", "LOCALHOST", "[::1]:9100", "[::1]"] {
            assert_eq!(policy().decide(&headers(Some(host), &[])), Decision::Allow(None), "{host}");
        }
    }

    #[test]
    fn other_host_names_are_refused() {
        for host in [
            "evil.example.test:9100",
            "127.0.0.1.evil.example.test",
            "localhost.evil.example.test:9100",
            "127.0.0.1:",
            "127.0.0.1:9100x",
            "127.0.0.1:99999999",
            "127.0.0.1:+80",
            "127.0.0.1@evil.example.test",
            "",
        ] {
            assert_eq!(policy().decide(&headers(Some(host), &[])), Decision::ForeignHost, "{host}");
        }
        assert_eq!(policy().decide(&headers(None, &[])), Decision::ForeignHost);
    }

    #[test]
    fn only_listed_origins_are_allowed() {
        let host = Some("127.0.0.1:9100");
        assert_eq!(
            policy().decide(&headers(host, &["https://app.example.test"])),
            Decision::Allow(Some("https://app.example.test".to_string()))
        );
        assert_eq!(
            policy().decide(&headers(host, &["HTTPS://APP.EXAMPLE.TEST"])),
            Decision::Allow(Some("HTTPS://APP.EXAMPLE.TEST".to_string()))
        );
        for origin in [
            "https://other.example.test",
            "http://app.example.test",
            "https://app.example.test.evil.example.test",
            "https://app.example.test:8443",
        ] {
            assert_eq!(
                policy().decide(&headers(host, &[origin])),
                Decision::Unlisted(origin.to_string()),
                "{origin}"
            );
        }
        for origin in ["null", ""] {
            assert_eq!(policy().decide(&headers(host, &[origin])), Decision::UnknownOrigin, "{origin}");
        }
    }

    #[test]
    fn only_plain_website_addresses_are_put_to_the_user() {
        for origin in [
            "https://shop.example.test",
            "http://localhost:5173",
            "https://xn--bcher-kva.example.test",
            "http://192.168.1.20:8080",
            "https://[::1]:8443",
            "https://a-b.example.test:65535",
        ] {
            assert!(is_website(origin), "{origin}");
        }
        for origin in [
            "null",
            "",
            "https://",
            "ftp://example.test",
            "chrome-extension://abcdefgh",
            "file://",
            "https://user@example.test",
            "https://example.test/path",
            "https://example.test?x",
            "https://example.test#x",
            "https://exa mple.test",
            "https://example.test\" & do shell script",
            "https://example..test",
            "https://-example.test",
            "https://example.test:",
            "https://example.test:0x50",
            "https://example.test:+80",
            "https://example.test:99999",
            "https://[::1",
            "https://[nonsense]",
            "https://b\u{fc}cher.example.test",
            "https://example.test\nAllow",
        ] {
            assert!(!is_website(origin), "{origin}");
        }
        let long = format!("https://{}.test", "a".repeat(MAX_HOST_LENGTH));
        assert!(!is_website(&long));
    }

    #[test]
    fn requests_a_browser_labels_as_cross_site_are_refused_without_an_origin() {
        for (site, expected) in [
            ("cross-site", Decision::UnknownOrigin),
            ("same-site", Decision::UnknownOrigin),
            ("CROSS-SITE", Decision::UnknownOrigin),
            ("something-new", Decision::UnknownOrigin),
            ("none", Decision::Allow(None)),
            ("same-origin", Decision::Allow(None)),
        ] {
            let mut request = headers(Some("127.0.0.1:9100"), &[]);
            request.insert(HEADER_FETCH_SITE, HeaderValue::from_str(site).unwrap());
            assert_eq!(policy().decide(&request), expected, "{site}");
        }
        // An allowed origin is still allowed when the browser labels it cross-site.
        let mut request = headers(Some("127.0.0.1:9100"), &["https://app.example.test"]);
        request.insert(HEADER_FETCH_SITE, HeaderValue::from_static("cross-site"));
        assert!(matches!(policy().decide(&request), Decision::Allow(Some(_))));
    }

    #[test]
    fn two_origin_headers_are_refused() {
        let twice = headers(Some("127.0.0.1:9100"), &["https://app.example.test", "https://app.example.test"]);
        assert_eq!(policy().decide(&twice), Decision::UnknownOrigin);
    }

    #[test]
    fn an_allowed_origin_does_not_excuse_a_foreign_host() {
        let request = headers(Some("evil.example.test"), &["https://app.example.test"]);
        assert_eq!(policy().decide(&request), Decision::ForeignHost);
    }
}
