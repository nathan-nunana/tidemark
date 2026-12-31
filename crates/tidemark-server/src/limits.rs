//! What keeps one client from tying up a listener: its headers must arrive
//! within [`HEADER_TIMEOUT`], at most [`MAX_IN_FLIGHT`] requests run at once,
//! and each, body included, must finish within [`REQUEST_TIMEOUT`].

use std::{io, net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    Router,
    extract::Request,
    http::StatusCode,
    middleware::{self, Next},
    response::IntoResponse,
};
use axum_server::Handle;
use tokio::sync::Semaphore;

use crate::api::ApiError;

/// Longest a client may take to send a request's headers. Without it a
/// client sending them a byte at a time holds a connection for good.
pub const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// Most requests one listener serves at once. More get 503 straight away,
/// so a flood can't queue without bound.
pub const MAX_IN_FLIGHT: usize = 256;
/// Most signed webhooks the intake reads at once. They come from
/// PagerDuty and GitHub, a few at a time.
pub const MAX_SIGNED_IN_FLIGHT: usize = 32;
/// Longest a request may take, body included, so a slow sender can't keep
/// its place. The largest body, a 32 MiB Terraform plan, needs about
/// 0.5 MiB/s.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// `router` with at most `max_in_flight` requests at once, each cut off
/// after `timeout`.
pub fn bounded<S>(router: Router<S>, max_in_flight: usize, timeout: Duration) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let slots = Arc::new(Semaphore::new(max_in_flight));
    router.layer(middleware::from_fn(move |request: Request, next: Next| {
        let slots = slots.clone();
        async move {
            let Ok(_slot) = slots.try_acquire_owned() else {
                return ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "too many requests at once; try again shortly",
                )
                .into_response();
            };
            match tokio::time::timeout(timeout, next.run(request)).await {
                Ok(response) => response,
                Err(_) => ApiError::new(StatusCode::REQUEST_TIMEOUT, "the request took too long")
                    .into_response(),
            }
        }
    }))
}

/// Serves `router` on `listener` until `handle` shuts it down, closing a
/// connection whose headers take longer than `header_timeout`. HTTP/2 is
/// refused: hyper has no header timeout for it, so one client could hold a
/// connection open for good.
pub async fn serve(
    listener: tokio::net::TcpListener,
    router: Router,
    header_timeout: Duration,
    handle: Handle<SocketAddr>,
) -> io::Result<()> {
    let mut server = axum_server::from_tcp(listener.into_std()?)?
        .http1_only()
        .handle(handle);
    server
        .http_builder()
        .http1()
        .header_read_timeout(header_timeout);
    server.serve(router.into_make_service()).await
}

/// Shuts `handles` down, letting open requests finish, when the server is
/// told to stop.
pub async fn stop_on_signal(handles: Vec<Handle<SocketAddr>>, signal: impl Future<Output = ()>) {
    signal.await;
    for handle in handles {
        handle.graceful_shutdown(None);
    }
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, routing::get};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        sync::Notify,
    };
    use tower::ServiceExt;

    use super::*;

    fn get_request(path: &str) -> Request {
        Request::get(path).body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn a_request_past_the_limit_or_too_slow_is_answered_at_once() {
        let release = Arc::new(Notify::new());
        let held = release.clone();
        let router = bounded(
            Router::new()
                .route("/held", get(move || async move { held.notified().await }))
                .route("/slow", get(|| tokio::time::sleep(Duration::from_secs(5))))
                .route("/quick", get(|| async {})),
            1,
            Duration::from_millis(200),
        );
        let first = tokio::spawn(router.clone().oneshot(get_request("/held")));
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let busy = router.clone().oneshot(get_request("/quick")).await.unwrap();
        assert_eq!(busy.status(), StatusCode::SERVICE_UNAVAILABLE);
        release.notify_one();
        assert_eq!(first.await.unwrap().unwrap().status(), StatusCode::OK);

        let slow = router.clone().oneshot(get_request("/slow")).await.unwrap();
        assert_eq!(slow.status(), StatusCode::REQUEST_TIMEOUT);
        // The slot comes back once a request ends, however it ended.
        let quick = router.oneshot(get_request("/quick")).await.unwrap();
        assert_eq!(quick.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_connection_whose_headers_stall_is_closed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = Handle::new();
        let router = Router::new().route("/", get(|| async { "ok" }));
        tokio::spawn(serve(
            listener,
            router,
            Duration::from_millis(200),
            handle.clone(),
        ));

        let mut stalled = TcpStream::connect(addr).await.unwrap();
        stalled
            .write_all(b"GET / HTTP/1.1\r\nHost: tm\r\n")
            .await
            .unwrap();
        let mut reply = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(2), stalled.read_to_end(&mut reply));
        // Closed by the server well before the client gave up.
        assert!(read.await.is_ok(), "the stalled connection stayed open");
        assert!(!String::from_utf8_lossy(&reply).contains("200 OK"));

        let mut whole = TcpStream::connect(addr).await.unwrap();
        whole
            .write_all(b"GET / HTTP/1.1\r\nHost: tm\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut reply = Vec::new();
        whole.read_to_end(&mut reply).await.unwrap();
        assert!(String::from_utf8_lossy(&reply).starts_with("HTTP/1.1 200 OK"));

        // HTTP/2 has no header timeout in hyper, so it isn't spoken at all.
        let mut h2 = TcpStream::connect(addr).await.unwrap();
        h2.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n")
            .await
            .unwrap();
        let mut reply = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(2), h2.read_to_end(&mut reply));
        assert!(read.await.is_ok(), "the HTTP/2 connection stayed open");
        assert!(
            reply.is_empty() || reply.starts_with(b"HTTP/1.1 "),
            "answered in HTTP/2: {reply:?}"
        );
        handle.graceful_shutdown(None);
    }
}
