//! Where audit events come from: an HTTP intake the API server posts to as
//! its audit webhook, or the CloudWatch Logs group EKS writes them to.

use std::{collections::HashMap, sync::Arc, time::Duration};

use aws_sdk_cloudwatchlogs::error::DisplayErrorContext;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State, rejection::JsonRejection},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
};
use axum_server::tls_rustls::RustlsConfig;
use subtle::ConstantTimeEq;
use time::OffsetDateTime;
use tokio::sync::Semaphore;

use crate::{
    audit::{self, Attribution, EventList},
    push::Buffer,
};

/// The API server batches audit events; with request and response bodies a
/// batch can be several megabytes.
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const POLL_EVERY: Duration = Duration::from_secs(10);
/// CloudWatch can take minutes to make an event searchable, so each poll
/// looks back this far, in milliseconds, and skips events it has already read.
const LOOK_BACK_MS: i64 = 5 * 60 * 1000;
/// EKS writes audit events to streams named `kube-apiserver-audit-...`.
const AUDIT_STREAM_PREFIX: &str = "kube-apiserver-audit";
/// Longest a client may take to send a request's headers, so one sending
/// them a byte at a time can't hold a connection for good.
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// Most requests served at once; more get 503. The API server sends one
/// batch at a time.
const MAX_IN_FLIGHT: usize = 16;
/// Longest a request may take, body included.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct Intake {
    token: Arc<str>,
    cluster: Arc<str>,
    changes: Buffer,
    actors: Buffer<Attribution>,
}

/// Serves `POST /audit` over HTTPS on a bound listener until the process
/// stops. It must be HTTPS: the API server reads its audit webhook config as
/// a kubeconfig, and client-go sends a kubeconfig's token only over TLS.
pub async fn serve_intake(
    listener: tokio::net::TcpListener,
    tls: RustlsConfig,
    token: Arc<str>,
    cluster: Arc<str>,
    changes: Buffer,
    actors: Buffer<Attribution>,
) {
    if let Ok(addr) = listener.local_addr() {
        tracing::info!(%addr, "receiving audit events");
    }
    let app = intake(token, cluster, changes, actors).into_make_service();
    // HTTP/1.1 only, offered and served: hyper has no header timeout for
    // HTTP/2, so one client could hold a connection open for good.
    let mut config = (*tls.get_inner()).clone();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    tls.reload_from_config(Arc::new(config));
    let served = match listener.into_std() {
        Ok(listener) => match axum_server::tls_rustls::from_tcp_rustls(listener, tls) {
            Ok(server) => {
                let mut server = server.http1_only();
                server
                    .http_builder()
                    .http1()
                    .header_read_timeout(HEADER_TIMEOUT);
                server.serve(app).await
            }
            Err(err) => Err(err),
        },
        Err(err) => Err(err),
    };
    if let Err(err) = served {
        tracing::error!(error = %err, "the audit intake stopped");
    }
}

fn intake(
    token: Arc<str>,
    cluster: Arc<str>,
    changes: Buffer,
    actors: Buffer<Attribution>,
) -> Router {
    let state = Intake {
        token,
        cluster,
        changes,
        actors,
    };
    let routes = Router::new()
        .route("/audit", post(receive))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        // Before the body is read, so the token is checked first.
        .layer(middleware::from_fn_with_state(state.clone(), require_token));
    // Outermost, so requests without a token count towards the limit too.
    bounded(routes, MAX_IN_FLIGHT, REQUEST_TIMEOUT).with_state(state)
}

/// `router` with at most `max_in_flight` requests at once, each cut off
/// after `timeout`.
fn bounded<S>(router: Router<S>, max_in_flight: usize, timeout: Duration) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let slots = Arc::new(Semaphore::new(max_in_flight));
    router.layer(middleware::from_fn(move |request: Request, next: Next| {
        let slots = slots.clone();
        async move {
            let Ok(_slot) = slots.try_acquire_owned() else {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            };
            tokio::time::timeout(timeout, next.run(request))
                .await
                .unwrap_or_else(|_| StatusCode::REQUEST_TIMEOUT.into_response())
        }
    }))
}

/// Checks the token before anything reads the body, so an unauthenticated
/// client can't make the agent parse a large request.
async fn require_token(
    State(intake): State<Intake>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let presented = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    // Anyone who could post here unchecked could name anyone as an actor.
    if presented.is_some_and(|t| bool::from(t.as_bytes().ct_eq(intake.token.as_bytes()))) {
        Ok(next.run(request).await)
    } else {
        // Said out loud: a webhook config without the token loses every actor.
        tracing::warn!("refused audit events without the right token");
        Err(StatusCode::UNAUTHORIZED)
    }
}

async fn receive(
    State(intake): State<Intake>,
    body: Result<Json<EventList>, JsonRejection>,
) -> StatusCode {
    let list = match body {
        Ok(Json(list)) => list,
        Err(rejection) => {
            tracing::warn!(
                error = rejection.body_text(),
                "could not read an audit batch"
            );
            return rejection.status();
        }
    };
    tracing::debug!(events = list.items.len(), "received audit events");
    let unreadable = list
        .items
        .into_iter()
        .filter(|event| {
            !audit::handle(
                event.clone(),
                &intake.cluster,
                &intake.changes,
                &intake.actors,
            )
        })
        .count();
    if unreadable > 0 {
        tracing::warn!(unreadable, "skipped audit events in an unexpected shape");
    }
    StatusCode::OK
}

/// Polls an EKS cluster's CloudWatch Logs group until the process stops,
/// starting from `since`. Credentials come from the default AWS chain:
/// IRSA, Pod Identity or the environment.
pub async fn poll_cloudwatch(
    group: String,
    since: OffsetDateTime,
    cluster: Arc<str>,
    changes: Buffer,
    actors: Buffer<Attribution>,
) {
    let config = aws_config::load_from_env().await;
    let client = aws_sdk_cloudwatchlogs::Client::new(&config);
    tracing::info!(group, "reading audit events from CloudWatch Logs");
    // Event IDs already read, with their times, so the look-back skips them.
    let mut seen: HashMap<String, i64> = HashMap::new();
    let mut newest = millis(since);
    let mut every = tokio::time::interval(POLL_EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        let start = newest - LOOK_BACK_MS;
        seen.retain(|_, at| *at >= start);
        let mut pages = client
            .filter_log_events()
            .log_group_name(&group)
            .log_stream_name_prefix(AUDIT_STREAM_PREFIX)
            .start_time(start)
            .into_paginator()
            .send();
        let mut unreadable = 0;
        while let Some(page) = pages.next().await {
            let page = match page {
                Ok(page) => page,
                Err(err) => {
                    tracing::warn!(error = %DisplayErrorContext(&err), "could not read audit events");
                    break;
                }
            };
            for event in page.events() {
                let (Some(id), Some(at), Some(message)) =
                    (event.event_id(), event.timestamp(), event.message())
                else {
                    continue;
                };
                if seen.insert(id.to_owned(), at).is_some() {
                    continue;
                }
                newest = newest.max(at);
                let readable = serde_json::from_str(message)
                    .is_ok_and(|value| audit::handle(value, &cluster, &changes, &actors));
                if !readable {
                    unreadable += 1;
                }
            }
        }
        if unreadable > 0 {
            tracing::warn!(unreadable, "skipped audit events in an unexpected shape");
        }
    }
}

fn millis(t: OffsetDateTime) -> i64 {
    i64::try_from(t.unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use serde_json::json;
    use tower::ServiceExt;

    use super::*;
    use crate::audit::tests::event_json;

    fn post(token: Option<&str>) -> axum::http::Request<Body> {
        let mut request =
            axum::http::Request::post("/audit").header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let secret = event_json(&json!({
            "level": "Metadata",
            "verb": "create",
            "objectRef": {"resource": "secrets", "namespace": "shop", "name": "db"},
            "responseObject": null
        }));
        let body = json!({
            "kind": "EventList",
            "apiVersion": "audit.k8s.io/v1",
            "items": [event_json(&json!({})), secret, {"unexpected": true}]
        });
        request.body(Body::from(body.to_string())).unwrap()
    }

    fn app() -> (Router, Buffer, Buffer<Attribution>) {
        let changes = Buffer::default();
        let actors = Buffer::default();
        let router = intake(
            "audit-token".into(),
            "kind".into(),
            changes.clone(),
            actors.clone(),
        );
        (router, changes, actors)
    }

    #[tokio::test]
    async fn intake_requires_token() {
        for token in [None, Some("wrong")] {
            let (router, changes, actors) = app();
            let response = router.oneshot(post(token)).await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!((changes.len(), actors.len()), (0, 0));
        }
    }

    #[tokio::test]
    async fn intake_reads_event_list() {
        let (router, changes, actors) = app();
        let response = router.oneshot(post(Some("audit-token"))).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(actors.len(), 1);
        assert_eq!(changes.len(), 1);
    }
}
