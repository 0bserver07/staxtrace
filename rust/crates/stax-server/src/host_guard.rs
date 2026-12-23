//! Request guard: anti-DNS-rebinding (Host) + anti-CSRF (Sec-Fetch-Site).
//!
//! The dashboard API has no authentication, so any request that reaches a
//! handler is treated as authorized. Two browser-driven attacks exploit that,
//! and this one outermost layer closes both:
//!
//! **1. DNS rebinding (read the whole store).** A page at
//! `http://attacker.example:PORT`, once its DNS flips to `127.0.0.1`, makes
//! same-origin `fetch()` calls the browser sends with `Host: attacker.example`.
//! Nothing inspected `Host`, and [`crate::cors`] passes a same-origin GET (no
//! `Origin`) straight through. We reject any `Host` that is not loopback
//! (`127.0.0.1`, `localhost`, `::1`) or listed in `$STAX_ALLOWED_HOSTS`
//! (comma-separated `host`/`host:port`, for a deliberate `--host 0.0.0.0`
//! LAN/tailnet bind). A missing `Host` is allowed — no rebinding vector without
//! a host name, and non-browser clients that always send `Host` are not the
//! threat.
//!
//! **2. CSRF (drive the write routes).** A plain cross-site `fetch(..., {mode:
//! 'no-cors'})` with a `text/plain` body is a "simple request" (no preflight),
//! so [`crate::cors`] never blocks it and the handler runs — triggering
//! `DELETE FROM usage_events` (backfill), currency/alias corruption, reindex
//! storms, etc. We refuse any state-changing method (not GET/HEAD/OPTIONS/TRACE)
//! whose `Sec-Fetch-Site` is `cross-site` or `same-site`. That header is set by
//! the browser and cannot be forged from JS. A browser too old to send it still
//! sends `Origin` with these requests, and that has to name the host the request
//! is for. A request with neither does not come from a web page.
//!
//! Mounted only on the main [`crate::app`], never on
//! [`crate::webhook_receiver_app`] — webhooks legitimately arrive with an
//! external `Host` and no `Sec-Fetch-Site`.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;

/// The host-parts always accepted, regardless of configuration.
const LOOPBACK: [&str; 3] = ["127.0.0.1", "localhost", "::1"];

/// Extra allowed authorities from `$STAX_ALLOWED_HOSTS`, parsed once.
///
/// Each entry is matched both as a bare host-part and as a full `host:port`
/// authority, so `STAX_ALLOWED_HOSTS=box.tail.ts.net` and
/// `STAX_ALLOWED_HOSTS=box.tail.ts.net:8081` both work.
fn extra_hosts() -> &'static BTreeSet<String> {
    static EXTRA: OnceLock<BTreeSet<String>> = OnceLock::new();
    EXTRA.get_or_init(|| {
        std::env::var("STAX_ALLOWED_HOSTS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_ascii_lowercase)
            .collect()
    })
}

/// The host-part of a `Host` value, lowercased, with any port removed.
///
/// `[::1]:8081` → `::1`, `127.0.0.1:8081` → `127.0.0.1`, `localhost` →
/// `localhost`. A bracketed IPv6 literal is unwrapped; otherwise a single
/// trailing `:<digits>` is treated as the port and dropped.
fn host_part(value: &str) -> String {
    let value = value.trim();
    if let Some(rest) = value.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        return rest[..end].to_ascii_lowercase();
    }
    match value.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            host.to_ascii_lowercase()
        }
        _ => value.to_ascii_lowercase(),
    }
}

/// Is this `Host` value one we answer to?
fn is_allowed(value: &str) -> bool {
    let full = value.trim().to_ascii_lowercase();
    let host = host_part(value);
    LOOPBACK.contains(&host.as_str())
        || extra_hosts().contains(&host)
        || extra_hosts().contains(&full)
}

/// A method that can change server state (anything but GET/HEAD/OPTIONS/TRACE).
fn is_state_changing(method: &Method) -> bool {
    !matches!(
        *method,
        Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
    )
}

/// A cross-site browser context, per the unforgeable `Sec-Fetch-Site` header.
fn is_cross_site(value: &str) -> bool {
    let site = value.trim().to_ascii_lowercase();
    site == "cross-site" || site == "same-site"
}

/// Does the browser say that another site's page sent this?
fn is_foreign(headers: &HeaderMap) -> bool {
    let text = |name| {
        headers
            .get(name)
            .map(|value: &HeaderValue| value.to_str().unwrap_or("not text"))
    };
    if let Some(site) = text(HeaderName::from_static("sec-fetch-site")) {
        return is_cross_site(site);
    }
    text(header::ORIGIN).is_some_and(|origin| {
        let page = origin.split_once("://").map_or(origin, |(_, page)| page);
        !text(header::HOST).is_some_and(|host| host.eq_ignore_ascii_case(page))
    })
}

/// Reject a rebound `Host` (any method) or a cross-site state-changing request.
/// Runs as the outermost layer, before CORS, path and method handling.
pub async fn guard(req: Request, next: Next) -> Response {
    // 1. Anti-DNS-rebinding. A missing Host has no rebinding vector.
    if let Some(value) = req.headers().get(header::HOST)
        && !value.to_str().map(is_allowed).unwrap_or(false)
    {
        return reject(
            "This server only answers requests addressed to localhost. If you \
             bound it to another host on purpose, list that host in \
             $STAX_ALLOWED_HOSTS.\n",
        );
    }
    // 2. Anti-CSRF.
    if is_state_changing(req.method()) && is_foreign(req.headers()) {
        return reject(
            "Cross-site state-changing requests are refused. Use the dashboard \
             on this origin.\n",
        );
    }
    next.run(req).await
}

fn reject(body: &'static str) -> Response {
    let mut res = Response::new(Body::from(body));
    *res.status_mut() = StatusCode::FORBIDDEN;
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_authorities_pass() {
        for h in [
            "127.0.0.1:8081",
            "127.0.0.1",
            "localhost:8081",
            "localhost",
            "LOCALHOST:8081",
            "[::1]:8081",
            "[::1]",
        ] {
            assert!(is_allowed(h), "{h} should be allowed");
        }
    }

    #[test]
    fn rebinding_hosts_are_rejected() {
        for h in [
            "rebind.attacker.example:8081",
            "attacker.example",
            "127.0.0.1.attacker.example:8081",
            "localhost.attacker.example",
            "evil.com:8081",
        ] {
            assert!(!is_allowed(h), "{h} should be rejected");
        }
    }

    #[test]
    fn host_part_strips_port_and_brackets() {
        assert_eq!(host_part("127.0.0.1:8081"), "127.0.0.1");
        assert_eq!(host_part("[::1]:8081"), "::1");
        assert_eq!(host_part("localhost"), "localhost");
        assert_eq!(host_part("Box.Tail.TS.net:8095"), "box.tail.ts.net");
    }

    #[test]
    fn state_changing_methods() {
        assert!(is_state_changing(&Method::POST));
        assert!(is_state_changing(&Method::PUT));
        assert!(is_state_changing(&Method::DELETE));
        assert!(is_state_changing(&Method::PATCH));
        assert!(!is_state_changing(&Method::GET));
        assert!(!is_state_changing(&Method::HEAD));
        assert!(!is_state_changing(&Method::OPTIONS));
    }

    #[test]
    fn cross_site_classification() {
        assert!(is_cross_site("cross-site"));
        assert!(is_cross_site("same-site"));
        assert!(is_cross_site("CROSS-SITE"));
        // same-origin and user-initiated navigation are legitimate.
        assert!(!is_cross_site("same-origin"));
        assert!(!is_cross_site("none"));
    }

    #[test]
    fn a_browser_without_fetch_metadata_is_judged_by_its_origin() {
        let from = |lines: &[(&'static str, &'static str)]| {
            let mut headers = HeaderMap::new();
            for (name, value) in lines {
                headers.insert(*name, HeaderValue::from_static(value));
            }
            is_foreign(&headers)
        };
        let host = ("host", "localhost:8095");
        assert!(from(&[host, ("origin", "http://attacker.example")]));
        assert!(from(&[host, ("origin", "http://localhost:3000")]));
        assert!(from(&[host, ("origin", "null")]));
        assert!(!from(&[host, ("origin", "http://localhost:8095")]));
        assert!(!from(&[host, ("origin", "http://LOCALHOST:8095")]));
        // Not a browser.
        assert!(!from(&[host]));
        // What the browser says outright wins: a proxy may have changed `Host`.
        let proxied = ("origin", "https://stax.example");
        assert!(!from(&[host, proxied, ("sec-fetch-site", "same-origin")]));
        assert!(from(&[host, ("sec-fetch-site", "cross-site")]));
    }
}
