//! Host-header allow-list — the anti-DNS-rebinding guard.
//!
//! Without this, any web page the user has open can rebind its own DNS name to
//! `127.0.0.1` and then reach this server with a same-origin `fetch`: the
//! browser treats the rebound page as same-origin, and the API has no auth. The
//! CORS layer does not help — a same-origin GET carries no `Origin` header and
//! [`crate::cors`] passes it straight through. This layer rejects any request
//! whose `Host` header names a host we are not actually served as, which is the
//! standard defence (the browser always sends the attacker's own domain in
//! `Host` during a rebinding attack).
//!
//! Allow-list: loopback (`127.0.0.1`, `localhost`, `::1`) plus anything in
//! `$STAX_ALLOWED_HOSTS` (comma-separated `host` or `host:port`), which is how a
//! deliberate non-loopback bind (`--host 0.0.0.0` for LAN/tailnet access) opts
//! the real address back in. A request with no `Host` header is allowed: there
//! is no rebinding vector without a host name, and non-browser clients (which
//! always send `Host` anyway) are not the threat here.
//!
//! This guard is mounted only on the main [`crate::app`], never on
//! [`crate::webhook_receiver_app`], because webhooks legitimately arrive with an
//! external `Host`.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, header};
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
    if let Some(rest) = value.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return rest[..end].to_ascii_lowercase();
        }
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
    LOOPBACK.contains(&host.as_str()) || extra_hosts().contains(&host) || extra_hosts().contains(&full)
}

/// Reject any request whose `Host` header is neither loopback nor explicitly
/// allowed. Runs as the outermost layer, before CORS, path and method handling.
pub async fn guard(req: Request, next: Next) -> Response {
    match req.headers().get(header::HOST) {
        // No Host header: no rebinding vector. Let it through.
        None => next.run(req).await,
        Some(value) => match value.to_str() {
            Ok(text) if is_allowed(text) => next.run(req).await,
            _ => reject(),
        },
    }
}

fn reject() -> Response {
    let body = "This server only answers requests addressed to localhost. If you \
                bound it to another host on purpose, list that host in \
                $STAX_ALLOWED_HOSTS.\n";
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
}
