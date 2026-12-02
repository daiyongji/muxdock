//! Loopback-only, same-origin HTTP transport. The owner capability never appears
//! in a request URL, static asset, export, or server-side request log.
use std::fmt::Write as _;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::Response;
use axum::routing::any;
use serde_json::json;
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

use crate::Options;
use crate::api::{Api, Command};

pub(crate) const MAX_BODY: usize = 64 * 1024;
const MAX_RESPONSE: usize = 2 * 1024 * 1024;

pub(crate) struct Host {
    pub api: Api,
    authority: String,
    origin: String,
    authorization: String,
    workers: Arc<Semaphore>,
}
impl Host {
    pub fn new(api: Api, authority: String, token: &str) -> Self {
        Self {
            api,
            origin: format!("http://{authority}"),
            authority,
            authorization: format!("Bearer {token}"),
            workers: Arc::new(Semaphore::new(4)),
        }
    }
}

pub(crate) fn router(host: Arc<Host>) -> Router {
    Router::new().fallback(any(handle)).with_state(host)
}

/// A web host owned by the `MuxDock` process on its existing Tokio runtime.
pub struct EmbeddedHost {
    url: String,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<Result<(), String>>,
}

impl std::fmt::Debug for EmbeddedHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Messages containing this handle must never log the capability URL.
        f.debug_struct("EmbeddedHost")
            .field("finished", &self.is_finished())
            .finish_non_exhaustive()
    }
}

impl EmbeddedHost {
    /// The browser URL, including the capability for this host's lifetime.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Whether the service has stopped, allowing an explicit open to retry.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }
}

impl Drop for EmbeddedHost {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        // Never join on the UI thread. Axum closes its listener and drains
        // accepted requests; already-started filesystem commits may finish.
    }
}

/// Start the loopback web host on the caller's Tokio runtime.
///
/// # Errors
///
/// Returns an error when the random capability cannot be generated or the
/// loopback port cannot bind. No listener survives a failed startup.
pub async fn start(options: Options) -> Result<EmbeddedHost, String> {
    let (listener, host, url) = prepare(options).await?;
    let (shutdown, receiver) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(serve(listener, host, async {
        let _ = receiver.await;
    }));
    Ok(EmbeddedHost {
        url,
        shutdown: Some(shutdown),
        task,
    })
}

/// Run the compatibility command-line host until Ctrl+C.
///
/// # Errors
///
/// Returns an error when the capability cannot be generated, the loopback port
/// cannot bind, or Axum terminates with a server error.
pub async fn run(options: Options) -> Result<(), String> {
    let (listener, host, url) = prepare(options).await?;
    println!("Orchestrator Web: {url}");
    println!(
        "Local management only. Share exports are offline snapshots. Ctrl+C stops this web host."
    );
    serve(listener, host, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await
}

async fn prepare(options: Options) -> Result<(tokio::net::TcpListener, Arc<Host>, String), String> {
    let mut random = [0_u8; 32];
    getrandom::fill(&mut random).map_err(|_| "Could not create a local access key.")?;
    let mut token = String::with_capacity(64);
    for byte in random {
        let _ = write!(token, "{byte:02x}");
    }
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, options.port))
        .await
        .map_err(|_| "Could not open the local web port.")?;
    let authority = listener
        .local_addr()
        .map_err(|_| "Local address unavailable.")?
        .to_string();
    let host = Arc::new(Host::new(
        Api::new(options.store, options.manager, options.catalog),
        authority.clone(),
        &token,
    ));
    Ok((listener, host, format!("http://{authority}/#key={token}")))
}

async fn serve(
    listener: tokio::net::TcpListener,
    host: Arc<Host>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    axum::serve(listener, router(host))
        .with_graceful_shutdown(shutdown)
        .await
        .map_err(|_| "The local web host ended with an error.".to_owned())
}

async fn handle(State(host): State<Arc<Host>>, request: Request) -> Response {
    let headers = request.headers();
    if headers.get("host").and_then(|h| h.to_str().ok()) != Some(host.authority.as_str())
        || headers
            .get("origin")
            .is_some_and(|h| h.to_str().ok() != Some(host.origin.as_str()))
        || headers
            .get("sec-fetch-site")
            .is_some_and(|h| h == "cross-site")
    {
        return error(StatusCode::FORBIDDEN, "origin_rejected");
    }
    if request.uri().query().is_some() {
        return error(StatusCode::BAD_REQUEST, "invalid_request");
    }
    let path = request.uri().path();
    if path == "/api" {
        if request.method() != Method::POST {
            return error(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed");
        }
        let authorized = headers
            .get("authorization")
            .is_some_and(|h| bool::from(h.as_bytes().ct_eq(host.authorization.as_bytes())));
        if !authorized {
            return error(StatusCode::UNAUTHORIZED, "unauthorized");
        }
        if headers.get("content-type").and_then(|h| h.to_str().ok()) != Some("application/json") {
            return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "json_required");
        }
        return execute(host, request).await;
    }
    if request.method() != Method::GET {
        return error(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed");
    }
    match path {
        "/" => response(
            StatusCode::OK,
            "text/html; charset=utf-8",
            include_str!("../web/index.html"),
        ),
        "/style.css" => response(
            StatusCode::OK,
            "text/css; charset=utf-8",
            include_str!("../web/style.css"),
        ),
        "/app.js" => response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_str!("../web/app.js"),
        ),
        "/context.js" => response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_str!("../web/context.js"),
        ),
        "/model.js" => response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_str!("../web/model.js"),
        ),
        _ => error(StatusCode::NOT_FOUND, "not_found"),
    }
}

async fn execute(host: Arc<Host>, request: Request) -> Response {
    let Ok(permit) = host.workers.clone().try_acquire_owned() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "busy");
    };
    let body = match tokio::time::timeout(
        Duration::from_secs(5),
        to_bytes(request.into_body(), MAX_BODY),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => return error(StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
        Err(_) => return error(StatusCode::REQUEST_TIMEOUT, "request_timeout"),
    };
    let Ok(command) = serde_json::from_slice::<Command>(&body) else {
        return error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    // A disconnected client never cancels an in-progress filesystem commit.
    // The permit is held by the actual worker, not the response future.
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        host.api.execute(command)
    })
    .await;
    match result {
        Ok(Ok(value)) => match serde_json::to_vec(&json!({"ok": true, "data": value})) {
            Ok(bytes) if bytes.len() <= MAX_RESPONSE => {
                response(StatusCode::OK, "application/json", bytes)
            }
            _ => error(StatusCode::INTERNAL_SERVER_ERROR, "response_unavailable"),
        },
        Ok(Err(e)) => error(StatusCode::CONFLICT, e.0),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "response_unavailable"),
    }
}

fn error(status: StatusCode, code: &str) -> Response {
    response(
        status,
        "application/json",
        json!({"ok": false, "error": code}).to_string(),
    )
}

fn response(status: StatusCode, content_type: &'static str, body: impl Into<Body>) -> Response {
    let mut response = Response::new(body.into());
    *response.status_mut() = status;
    let headers = response.headers_mut();
    for (name, value) in [
        ("content-type", content_type),
        ("cache-control", "no-store"),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        (
            "content-security-policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; base-uri 'none'; frame-ancestors 'none'; form-action 'none'",
        ),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod embedded_tests {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    use super::start;
    use crate::Options;
    use muxdock_platform::manager_workspace_store::FileManagerWorkspaces;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn embedded_host_serves_static_assets_and_stops_with_owner() {
        let root = tempfile::tempdir().unwrap();
        let host = start(Options {
            store: FileManagerWorkspaces::at(root.path().join("registry")),
            manager: None,
            catalog: None,
            port: 0,
        })
        .await
        .unwrap();
        assert!(!host.is_finished());
        let authority = host
            .url()
            .strip_prefix("http://")
            .and_then(|url| url.split('/').next())
            .unwrap()
            .to_owned();
        let mut stream = TcpStream::connect(&authority).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        write!(
            stream,
            "GET / HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK"));
        assert!(response.contains("Orchestrator"));
        drop(host);
        // Dropping the owner only signals shutdown; the accept loop releases
        // its listener when a worker thread next polls the server task, so
        // poll until the port refuses connections instead of asserting once.
        let address: std::net::SocketAddr = authority.parse().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while TcpStream::connect_timeout(&address, std::time::Duration::from_secs(1)).is_ok() {
            assert!(
                std::time::Instant::now() < deadline,
                "embedded host still accepts connections after its owner was dropped"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}
