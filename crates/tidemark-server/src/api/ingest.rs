//! `POST /v1/events`: agents and webhook bridges push batches of changes.
//! `POST /v1/actors`: agents name who made changes they sent earlier.

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::Response,
    routing::post,
};
use subtle::ConstantTimeEq;
use tidemark_core::{IncomingChange, Source};
use time::OffsetDateTime;

use super::ApiError;
use crate::{
    app::AppState,
    store::{AttributeOutcome, Attribution, IngestError, IngestOutcome},
};

const MAX_BATCH: usize = 1000;
const MAX_BODY_BYTES: usize = 5 * 1024 * 1024;

pub fn routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/events", post(ingest))
        .route("/v1/actors", post(actors))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        // Outermost, so the token is checked before anything reads the body.
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_ingest_token,
        ))
}

pub(super) async fn require_ingest_token(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    authorize(&state, request.headers())?;
    Ok(next.run(request).await)
}

async fn ingest(
    State(state): State<AppState>,
    body: Result<Json<Vec<IncomingChange>>, JsonRejection>,
) -> Result<(StatusCode, Json<IngestOutcome>), ApiError> {
    let Json(mut changes) =
        body.map_err(|rejection| ApiError::new(rejection.status(), rejection.body_text()))?;

    if changes.is_empty() || changes.len() > MAX_BATCH {
        return Err(ApiError::bad_request(format!(
            "a batch holds 1 to {MAX_BATCH} changes, got {}",
            changes.len()
        )));
    }
    for (index, change) in changes.iter_mut().enumerate() {
        state
            .redactor
            .redact(change)
            .map_err(|err| ApiError::bad_request(format!("change {}: {err}", index + 1)))?;
    }

    match state.store.ingest(changes, OffsetDateTime::now_utc()).await {
        Ok(outcome) => Ok((StatusCode::ACCEPTED, Json(outcome))),
        Err(IngestError::Invalid(message)) => Err(ApiError::bad_request(message)),
        Err(IngestError::Database(err)) => Err(anyhow::Error::from(err).into()),
    }
}

/// Actors come only from Kubernetes audit logs for now; other sources name
/// their actor when they send the change.
async fn actors(
    State(state): State<AppState>,
    body: Result<Json<Vec<Attribution>>, JsonRejection>,
) -> Result<(StatusCode, Json<AttributeOutcome>), ApiError> {
    let Json(attributions) =
        body.map_err(|rejection| ApiError::new(rejection.status(), rejection.body_text()))?;
    if attributions.is_empty() || attributions.len() > MAX_BATCH {
        return Err(ApiError::bad_request(format!(
            "a batch holds 1 to {MAX_BATCH} actors, got {}",
            attributions.len()
        )));
    }
    for (index, attribution) in attributions.iter().enumerate() {
        let position = index + 1;
        if attribution.raw_ref.trim().is_empty() || attribution.actor.trim().is_empty() {
            return Err(ApiError::bad_request(format!(
                "actor {position}: raw_ref and actor must not be blank"
            )));
        }
        state
            .redactor
            .check_identity("raw_ref", &attribution.raw_ref)
            .map_err(|err| ApiError::bad_request(format!("actor {position}: {err}")))?;
    }
    let outcome = state
        .store
        .attribute(&Source::Kubernetes, attributions, OffsetDateTime::now_utc())
        .await?;
    Ok((StatusCode::ACCEPTED, Json(outcome)))
}

/// Whether the request carries `Authorization: Bearer <expected>`, compared
/// in constant time.
pub(super) fn bearer_matches(headers: &HeaderMap, expected: &str) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|token| !token.is_empty())
        .is_some_and(|token| bool::from(token.as_bytes().ct_eq(expected.as_bytes())))
}

fn authorize(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    let Some(expected) = &state.ingest_token else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "ingest is disabled; start the server with --ingest-token or TIDEMARK_INGEST_TOKEN",
        ));
    };
    if bearer_matches(headers, expected) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "missing or wrong ingest token",
        ))
    }
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Request, StatusCode, header},
    };
    use serde_json::{Value, json};
    use tidemark_core::Source;

    use crate::{
        api::testing::send,
        app::AppState,
        store::tests::{incoming, memory_store, stored_by_ref},
    };

    async fn state(token: Option<&str>) -> AppState {
        AppState::new(memory_store().await, token.map(Into::into))
    }

    fn post(body: &Value, token: Option<&str>) -> Request<Body> {
        let mut request =
            Request::post("/v1/events").header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        request.body(Body::from(body.to_string())).unwrap()
    }

    fn batch(n: usize) -> Value {
        Value::Array(
            (0..n)
                .map(|i| {
                    serde_json::to_value(incoming(Source::Kubernetes, &format!("k8s:{i}"), None))
                        .unwrap()
                })
                .collect(),
        )
    }

    #[tokio::test]
    async fn ingest_requires_token() {
        let (status, body) = send(state(None).await, post(&batch(1), Some("dev"))).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            body["error"],
            "ingest is disabled; start the server with --ingest-token or TIDEMARK_INGEST_TOKEN"
        );

        let (status, body) = send(state(Some("dev")).await, post(&batch(1), None)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"], "missing or wrong ingest token");

        let (status, _) = send(state(Some("dev")).await, post(&batch(1), Some("nope"))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn ingest_accepts_and_counts_duplicates() {
        let state = state(Some("dev")).await;
        let (status, body) = send(state.clone(), post(&batch(1), Some("dev"))).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(body, json!({"accepted": 1, "duplicates": 0}));

        let (_, body) = send(state, post(&batch(1), Some("dev"))).await;
        assert_eq!(body, json!({"accepted": 0, "duplicates": 1}));
    }

    #[tokio::test]
    async fn ingest_redacts_before_storage() {
        let state = state(Some("dev")).await;
        let mut change = incoming(Source::Gitlab, "gl:1", None);
        change.summary = "cloned with glpat-aaaaaaaaaaaaaaaaaaaa".into();
        send(state.clone(), post(&json!([change]), Some("dev"))).await;

        let stored = stored_by_ref(&state.store, "gl:1").await;
        assert!(stored.summary.contains("[redacted]"), "{}", stored.summary);
        assert!(!stored.summary.contains("glpat-"));
    }

    #[tokio::test]
    async fn rejects_empty_and_oversized_batches() {
        let state = state(Some("dev")).await;
        let (status, body) = send(state.clone(), post(&batch(0), Some("dev"))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "a batch holds 1 to 1000 changes, got 0");

        let (status, body) = send(state, post(&batch(1001), Some("dev"))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "a batch holds 1 to 1000 changes, got 1001");
    }

    #[tokio::test]
    async fn rejects_credentials_in_identity_fields() {
        let mut change = incoming(Source::Gitlab, "https://u:pw@ci.example.com/run/1", None);
        change.summary = "ok".into();
        let (status, body) = send(
            state(Some("dev")).await,
            post(&json!([change]), Some("dev")),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body["error"],
            "change 1: raw_ref looks like it contains a credential; send a reference without it"
        );
    }

    fn post_actors(body: &Value, token: Option<&str>) -> Request<Body> {
        let mut request =
            Request::post("/v1/actors").header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        request.body(Body::from(body.to_string())).unwrap()
    }

    #[tokio::test]
    async fn actors_endpoint_requires_token() {
        let state = state(Some("dev")).await;
        send(state.clone(), post(&batch(1), Some("dev"))).await;
        let body = json!([{"raw_ref": "k8s:0", "actor": "kubernetes-admin"}]);

        let (status, _) = send(state.clone(), post_actors(&body, None)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(stored_by_ref(&state.store, "k8s:0").await.actor, "unknown");

        let (status, reply) = send(state.clone(), post_actors(&body, Some("dev"))).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(
            reply,
            json!({"attributed": 1, "pending": 0, "unchanged": 0})
        );
        assert_eq!(
            stored_by_ref(&state.store, "k8s:0").await.actor,
            "kubernetes-admin"
        );
    }

    #[tokio::test]
    async fn actors_endpoint_rejects_blank_fields() {
        let body = json!([{"raw_ref": "k8s:0", "actor": " "}]);
        let (status, reply) = send(state(Some("dev")).await, post_actors(&body, Some("dev"))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            reply["error"],
            "actor 1: raw_ref and actor must not be blank"
        );
    }

    #[tokio::test]
    async fn malformed_body_is_rejected_after_auth() {
        let request = Request::post("/v1/events")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("not json"))
            .unwrap();
        let (status, _) = send(state(Some("dev")).await, request).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, body) = send(
            state(Some("dev")).await,
            post(&json!([{"source": "kubernetes"}]), Some("dev")),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            body["error"].as_str().unwrap().contains("missing field"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn empty_configured_token_disables_ingest() {
        for token in ["", "   "] {
            let (status, _) = send(state(Some(token)).await, post(&batch(1), None)).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "token {token:?}");
            let (status, _) = send(state(Some(token)).await, post(&batch(1), Some(""))).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "token {token:?}");
        }
    }

    #[tokio::test]
    async fn unauthenticated_request_body_is_never_read() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let polled = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&polled);
        let stream = futures_util::stream::poll_fn(move |_| {
            flag.store(true, Ordering::SeqCst);
            std::task::Poll::Ready(None::<Result<axum::body::Bytes, std::io::Error>>)
        });
        let request = Request::post("/v1/events")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from_stream(stream))
            .unwrap();

        let (status, _) = send(state(Some("dev")).await, request).await;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(
            !polled.load(Ordering::SeqCst),
            "body was read before the token was checked"
        );
    }
}
