//! The `/v1` HTTP API. Errors are JSON: `{"error": "..."}`.

mod agents;
mod alerts;
mod audit;
mod changes;
mod demo;
mod health;
mod ingest;
mod pagerduty;
mod services;
mod sources;
mod terraform;
mod webhooks;
mod workloads;

use axum::{
    Json, Router,
    extract::Request,
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::json;

use crate::app::AppState;

pub fn routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .merge(ingest::routes(state))
        .merge(agents::heartbeat_routes(state))
        .merge(health::report_routes(state))
        .merge(health::routes(state))
        .merge(agents::routes(state))
        .merge(changes::routes(state))
        .merge(audit::routes(state))
        .merge(sources::routes(state))
        .merge(services::routes(state))
        .merge(alerts::routes(state))
        .merge(workloads::routes(state))
        .merge(terraform::routes(state))
        .merge(demo::routes(state))
}

/// What agents, CI and webhooks send to the intake listener, each checked
/// by token before its body is read. The listener may listen beyond
/// loopback, so nothing here reads stored changes.
pub fn intake_routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .merge(ingest::routes(state))
        .merge(agents::heartbeat_routes(state))
        .merge(health::report_routes(state))
        .merge(alerts::receive_routes(state))
        .merge(webhooks::routes(state))
        .merge(terraform::routes(state))
}

/// The intake's webhooks that sign their body, so anyone can make them
/// read one before it is checked.
pub fn signed_intake_routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .merge(pagerduty::routes())
        .merge(webhooks::github_routes(state))
}

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
}

/// `rows` from a read that fetches at most `max` and one more, refused when
/// the window held more than `max` rather than answered in part.
pub(crate) fn at_most<T>(rows: Vec<T>, max: usize, what: &str) -> Result<Vec<T>, ApiError> {
    if rows.len() > max {
        return Err(ApiError::bad_request(format!(
            "the window holds more than {max} {what}; ask for a shorter one"
        )));
    }
    Ok(rows)
}

impl From<anyhow::Error> for ApiError {
    fn from(err: anyhow::Error) -> Self {
        // A value the database refused is the sender's to drop, not a
        // failure to retry.
        let refused = err
            .chain()
            .filter_map(|cause| cause.downcast_ref::<sqlx::Error>())
            .find(|cause| crate::store::unstorable(cause));
        if let Some(message) = refused.and_then(sqlx::Error::as_database_error) {
            return Self::bad_request(format!("a value can't be stored: {}", message.message()));
        }
        tracing::error!(error = format!("{err:#}"), "request failed");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal error; check the server logs",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

/// Without sign-in, refuse any Host other than a loopback name.
/// The server only binds to loopback, but a web page could still reach it
/// through DNS rebinding, and the browser would then send the page's host.
pub async fn loopback_host_only(request: Request, next: Next) -> Result<Response, ApiError> {
    let host = request
        .headers()
        .get(header::HOST)
        .map(|value| value.to_str().unwrap_or_default());
    if host.is_none_or(is_loopback_host) {
        Ok(next.run(request).await)
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "reads are only served to localhost unless sign-in is set up",
        ))
    }
}

fn is_loopback_host(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => host.rsplit_once(':').map_or(host, |(name, _)| name),
    };
    name.eq_ignore_ascii_case("localhost")
        || name
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
pub(crate) mod testing {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use serde_json::Value;
    use tower::ServiceExt;

    use crate::app::{AppState, intake_router, router};

    pub(crate) async fn send(state: AppState, request: Request<Body>) -> (StatusCode, Value) {
        respond(router(state), request).await
    }

    /// As `send`, on the intake listener.
    pub(crate) async fn send_intake(
        state: AppState,
        request: Request<Body>,
    ) -> (StatusCode, Value) {
        respond(intake_router(state), request).await
    }

    async fn respond(router: axum::Router, request: Request<Body>) -> (StatusCode, Value) {
        let response = router.oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}
