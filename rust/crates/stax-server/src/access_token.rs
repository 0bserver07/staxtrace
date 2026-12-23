//! The login for a dashboard that is bound beyond this machine (H1 of the
//! 2026-11-13 review).
//!
//! On loopback the [`crate::host_guard`] is enough: only this machine can
//! connect, and a web page cannot get past the `Host` and `Sec-Fetch-Site`
//! checks. Once the bind is a LAN or tailnet address, any host that can reach it
//! can send `Host: localhost` with `curl` and read every transcript, so an
//! exposed server asks for a token on every request. `stax-server` adds this
//! layer only then; a loopback server, and the webhook receiver, never do.
//!
//! The token lives in the data directory (`access-token`, mode 0600), created
//! on first use. Open `http://host:port/?token=<token>` once: the browser gets
//! an `HttpOnly`, `SameSite=Strict` cookie and is sent on to the page without
//! the token in its address. Scripts send `Authorization: Bearer <token>`.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use tower::Layer as _;

/// The token's file name in the data directory.
pub const TOKEN_FILE: &str = "access-token";
const COOKIE: &str = "stax_token";

/// Where the token for this data directory is kept.
#[must_use]
pub fn token_path(data_dir: &Path) -> PathBuf {
    data_dir.join(TOKEN_FILE)
}

/// The token of this data directory, created (128 random bits) on first use.
///
/// # Errors
/// The file cannot be read or written, or the system has no random source.
pub fn load_or_create(data_dir: &Path) -> std::io::Result<String> {
    let path = token_path(data_dir);
    if let Ok(text) = std::fs::read_to_string(&path) {
        let token = text.trim().to_owned();
        if token.len() >= 32 {
            return Ok(token);
        }
    }
    let mut bytes = [0_u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    writeln!(options.open(&path)?, "{token}")?;
    Ok(token)
}

/// `app`, answering only requests that carry `token`.
pub fn require(app: Router, token: &str) -> Router {
    let token: Arc<str> = token.into();
    let checked =
        axum::middleware::from_fn(move |req, next| check(Arc::clone(&token), req, next)).layer(app);
    Router::new().fallback_service(checked)
}

async fn check(token: Arc<str>, req: Request, next: Next) -> Response {
    if carries(&req, &token) {
        return next.run(req).await;
    }
    let query = req.uri().query().unwrap_or_default();
    let offered = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("token="));
    if !offered.is_some_and(|given| same(given.as_bytes(), token.as_bytes())) {
        return text(
            StatusCode::UNAUTHORIZED,
            "This dashboard is open to the network, so it asks for a token. Open it once with \
             ?token=<token> added to the address; the token is in the access-token file of \
             its data directory (~/.staxtrace by default).\n",
        );
    }
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        return next.run(req).await;
    }
    // Keep the token out of the address bar, the history and any Referer.
    let rest: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.starts_with("token="))
        .collect();
    let mut target = req.uri().path().to_owned();
    if !rest.is_empty() {
        target = format!("{target}?{}", rest.join("&"));
    }
    let mut response = text(StatusCode::SEE_OTHER, "");
    let headers = response.headers_mut();
    if let Ok(location) = HeaderValue::from_str(&target) {
        headers.insert(header::LOCATION, location);
    }
    if let Ok(cookie) = HeaderValue::from_str(&format!(
        "{COOKIE}={token}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Strict"
    )) {
        headers.insert(header::SET_COOKIE, cookie);
    }
    response
}

/// Does the request already hold the token, as a bearer or as our cookie?
fn carries(req: &Request, token: &str) -> bool {
    let bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|given| same(given.trim().as_bytes(), token.as_bytes()));
    bearer
        || req
            .headers()
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(';'))
            .filter_map(|pair| pair.trim().strip_prefix(COOKIE))
            .filter_map(|rest| rest.strip_prefix('='))
            .any(|given| same(given.as_bytes(), token.as_bytes()))
}

/// Equality whose time does not depend on where the first difference is.
fn same(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0_u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

fn text(status: StatusCode, body: &'static str) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use tower::ServiceExt as _;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    async fn ask(uri: &str, headers: &[(&str, &str)]) -> Response {
        let app = require(Router::new().route("/x", get(|| async { "secret" })), TOKEN);
        let mut request = Request::builder().uri(uri);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        app.oneshot(request.body(Body::empty()).expect("request"))
            .await
            .expect("response")
    }

    #[tokio::test]
    async fn only_the_token_opens_an_exposed_dashboard() {
        assert_eq!(ask("/x", &[]).await.status(), StatusCode::UNAUTHORIZED);
        for (name, value) in [
            ("authorization", format!("Bearer {}", "f".repeat(32))),
            ("cookie", format!("{COOKIE}=short")),
            ("host", "localhost".to_owned()),
        ] {
            let status = ask("/x", &[(name, &value)]).await.status();
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{name}");
        }
        let bearer = format!("Bearer {TOKEN}");
        assert_eq!(
            ask("/x", &[("authorization", &bearer)]).await.status(),
            StatusCode::OK
        );
        let cookie = format!("theme=dark; {COOKIE}={TOKEN}");
        assert_eq!(
            ask("/x", &[("cookie", &cookie)]).await.status(),
            StatusCode::OK
        );
    }

    /// One visit with the token in the address trades it for a cookie and
    /// drops it from the address; the rest of the query survives.
    #[tokio::test]
    async fn a_token_in_the_address_becomes_a_cookie() {
        let response = ask(&format!("/x?tab=cost&token={TOKEN}"), &[]).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(response.headers()[header::LOCATION], "/x?tab=cost");
        let cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .expect("ascii");
        assert!(
            cookie.starts_with(&format!("{COOKIE}={TOKEN};")),
            "{cookie}"
        );
        assert!(
            cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"),
            "{cookie}"
        );
        assert_eq!(
            ask("/x?token=nope", &[]).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_token_is_created_once_and_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("stax-token-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let first = load_or_create(&dir).expect("created");
        assert_eq!(first.len(), 32);
        assert_eq!(load_or_create(&dir).expect("read back"), first);
        let mode = std::fs::metadata(token_path(&dir))
            .expect("file")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
