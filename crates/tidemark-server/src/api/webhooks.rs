//! `POST /v1/webhooks/gitlab` and `POST /v1/webhooks/github`: GitLab's and
//! GitHub's webhooks, on the intake listener.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Request, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::Response,
    routing::post,
};
use subtle::ConstantTimeEq;
use tidemark_core::Collector;
use time::OffsetDateTime;

use super::{ApiError, pagerduty::signed};
use crate::{
    app::AppState,
    github::{self, Github},
    gitlab::{Gitlab, Hook},
    store::{IngestError, IngestOutcome},
};
use std::time::Duration;

use tidemark_core::IncomingChange;
use tokio::sync::Semaphore;

/// GitLab sends the webhook's secret token in this header.
const TOKEN_HEADER: &str = "x-gitlab-token";
/// GitHub signs each body with the webhook's secret in this header.
const SIGNATURE_HEADER: &str = "x-hub-signature-256";
const EVENT_HEADER: &str = "x-github-event";
const DELIVERY_HEADER: &str = "x-github-delivery";
const MAX_BODY_BYTES: usize = 5 * 1024 * 1024;
/// GitHub sends webhook bodies of up to 25 MB.
const MAX_GITHUB_BODY_BYTES: usize = 25 * 1024 * 1024;

pub fn routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .merge(gitlab_routes(state).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)))
        .merge(
            Router::new()
                .route("/v1/webhooks/github", post(github))
                .route_layer(middleware::from_fn_with_state(state.clone(), guard_github))
                .layer(DefaultBodyLimit::max(MAX_GITHUB_BODY_BYTES)),
        )
}

/// GitHub deliveries read at once. The signature covers the whole body, so
/// each is buffered before it can be checked; this bounds that memory.
const GITHUB_AT_ONCE: usize = 4;
/// GitHub gives up on a delivery after 10 seconds, so a slower sender isn't
/// GitHub and loses its turn.
const GITHUB_DELIVERY_TIME: Duration = Duration::from_secs(20);

/// Checks what it can before the body is read: GitHub webhooks are on and
/// the signature header is well formed. Anyone can forge a well-formed
/// header, so deliveries also take turns, at most [`GITHUB_AT_ONCE`] at a
/// time and each within [`GITHUB_DELIVERY_TIME`]; the handler checks the
/// signature itself. A delivery waits for its turn rather than being
/// refused, because GitHub doesn't resend a refused one.
async fn guard_github(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    static TURNS: Semaphore = Semaphore::const_new(GITHUB_AT_ONCE);
    if state.github_secret.is_none() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "GitHub webhooks are off; start the server with --github-webhook-secret",
        ));
    }
    let well_formed = request
        .headers()
        .get(SIGNATURE_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("sha256="))
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()));
    if !well_formed {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "missing or wrong X-Hub-Signature-256",
        ));
    }
    let _turn = TURNS
        .acquire()
        .await
        .expect("the semaphore is never closed");
    tokio::time::timeout(GITHUB_DELIVERY_TIME, next.run(request))
        .await
        .map_err(|_| {
            tracing::warn!("a GitHub delivery took too long to arrive; refused it");
            ApiError::new(StatusCode::REQUEST_TIMEOUT, "the delivery took too long")
        })
}

fn gitlab_routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/webhooks/gitlab", post(gitlab))
        // Checks the secret before the handler reads the body. A route layer,
        // so any other path is a plain 404.
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_gitlab_secret,
        ))
}

async fn require_gitlab_secret(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let Some(expected) = &state.gitlab_secret else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "GitLab webhooks are off; start the server with --gitlab-webhook-secret",
        ));
    };
    let presented = request
        .headers()
        .get(TOKEN_HEADER)
        .map(axum::http::HeaderValue::as_bytes)
        .filter(|token| !token.is_empty());
    if presented.is_some_and(|token| bool::from(token.ct_eq(expected.as_bytes()))) {
        Ok(next.run(request).await)
    } else {
        Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "missing or wrong X-Gitlab-Token",
        ))
    }
}

async fn gitlab(
    State(state): State<AppState>,
    body: Result<Json<Hook>, JsonRejection>,
) -> Result<(StatusCode, Json<IngestOutcome>), ApiError> {
    let Json(hook) =
        body.map_err(|rejection| ApiError::new(rejection.status(), rejection.body_text()))?;
    let now = OffsetDateTime::now_utc();
    store(&state, Gitlab.collect(hook, now), now).await
}

/// GitHub's webhooks. The signature is checked before the body is parsed, and
/// events Tidemark doesn't use are accepted and ignored, so GitHub doesn't
/// mark the hook as failing.
async fn github(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<IngestOutcome>), ApiError> {
    let Some(secret) = &state.github_secret else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "GitHub webhooks are off; start the server with --github-webhook-secret",
        ));
    };
    let header = |name| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    };
    if !signed(
        secret.as_bytes(),
        &body,
        header(SIGNATURE_HEADER),
        "sha256=",
    ) {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "missing or wrong X-Hub-Signature-256",
        ));
    }
    let hook = github::Hook::parse(header(EVENT_HEADER), header(DELIVERY_HEADER), &body)
        .map_err(ApiError::bad_request)?;
    let now = OffsetDateTime::now_utc();
    store(&state, Github.collect(hook, now), now).await
}

async fn store(
    state: &AppState,
    mut changes: Vec<IncomingChange>,
    now: OffsetDateTime,
) -> Result<(StatusCode, Json<IngestOutcome>), ApiError> {
    if changes.is_empty() {
        return Ok((StatusCode::ACCEPTED, Json(IngestOutcome::default())));
    }
    for change in &mut changes {
        state
            .redactor
            .redact(change)
            .map_err(|err| ApiError::bad_request(err.to_string()))?;
    }
    match state.store.ingest(changes, now).await {
        Ok(outcome) => Ok((StatusCode::ACCEPTED, Json(outcome))),
        Err(IngestError::Invalid(message)) => Err(ApiError::bad_request(message)),
        Err(IngestError::Database(err)) => Err(anyhow::Error::from(err).into()),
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
        app::{AppState, intake_router},
        github::tests::push_hook,
        gitlab::tests::{SHA, merge_hook, pipeline_hook},
        store::tests::{incoming, memory_store, stored_by_ref},
    };

    async fn state() -> AppState {
        let mut state = AppState::new(memory_store().await, None);
        state.gitlab_secret = Some("hook-secret".into());
        state
    }

    fn hook(body: &Value, token: Option<&str>) -> Request<Body> {
        let mut request =
            Request::post("/v1/webhooks/gitlab").header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            request = request.header("X-Gitlab-Token", token);
        }
        request.body(Body::from(body.to_string())).unwrap()
    }

    async fn deliver(state: &AppState, request: Request<Body>) -> (StatusCode, Value) {
        use tower::ServiceExt;
        let response = intake_router(state.clone()).oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn refuses_a_missing_or_wrong_secret() {
        let state = state().await;
        for token in [None, Some(""), Some("nope")] {
            let (status, body) = deliver(&state, hook(&merge_hook(), token)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{token:?}");
            assert_eq!(body["error"], "missing or wrong X-Gitlab-Token");
        }
    }

    #[tokio::test]
    async fn unauthenticated_body_is_never_read() {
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
        let request = Request::post("/v1/webhooks/gitlab")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from_stream(stream))
            .unwrap();
        let (status, _) = deliver(&state().await, request).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(
            !polled.load(Ordering::SeqCst),
            "body was read before the secret was checked"
        );
    }

    #[tokio::test]
    async fn is_off_without_a_secret() {
        let state = AppState::new(memory_store().await, None);
        let (status, _) = deliver(&state, hook(&merge_hook(), Some(""))).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn intake_listener_serves_nothing_that_reads() {
        let state = state().await;
        for path in ["/v1/changes", "/v1/gaps", "/v1/sources", "/v1/audit", "/"] {
            let request = Request::get(path).body(Body::empty()).unwrap();
            let (status, _) = deliver(&state, request).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[tokio::test]
    async fn intake_listener_takes_agent_changes_and_heartbeats() {
        let mut state = state().await;
        state.ingest_token = Some("dev".into());
        let post = |path: &str, body: Value| {
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer dev")
                .body(Body::from(body.to_string()))
                .unwrap()
        };
        let change = serde_json::to_value(incoming(Source::Kubernetes, "k8s:1", None)).unwrap();
        let (status, body) = deliver(&state, post("/v1/events", json!([change]))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let (status, body) =
            deliver(&state, post("/v1/heartbeat", json!({"cluster": "prod"}))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    #[tokio::test]
    async fn intake_listener_answers_health_checks() {
        let request = Request::get("/healthz").body(Body::empty()).unwrap();
        let (status, body) = deliver(&state().await, request).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "ok");
    }

    #[tokio::test]
    async fn main_listener_has_no_webhook_route() {
        let (status, _) = send(state().await, hook(&merge_hook(), Some("hook-secret"))).await;
        assert_ne!(status, StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn ignored_hooks_are_accepted_without_storing() {
        let push = json!({"object_kind": "push"});
        let (status, body) = deliver(&state().await, hook(&push, Some("hook-secret"))).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(body, json!({"accepted": 0, "duplicates": 0}));
    }

    #[tokio::test]
    async fn redelivered_hook_is_a_duplicate() {
        let state = state().await;
        let (_, first) = deliver(&state, hook(&merge_hook(), Some("hook-secret"))).await;
        assert_eq!(first, json!({"accepted": 1, "duplicates": 0}));
        let (_, again) = deliver(&state, hook(&merge_hook(), Some("hook-secret"))).await;
        assert_eq!(again, json!({"accepted": 0, "duplicates": 1}));
    }

    #[tokio::test]
    async fn merge_pipeline_and_rollout_are_one_change() {
        let state = state().await;
        deliver(&state, hook(&merge_hook(), Some("hook-secret"))).await;
        deliver(&state, hook(&pipeline_hook("success"), Some("hook-secret"))).await;
        let rollout = incoming(
            Source::Kubernetes,
            "k8s:prod/Deployment/shop/payments/9",
            Some(SHA),
        );
        state
            .store
            .ingest(vec![rollout], time::OffsetDateTime::now_utc())
            .await
            .unwrap();

        let merge = stored_by_ref(
            &state.store,
            "gitlab:gitlab.example.com:8443/30/merge_request/16/merge",
        )
        .await;
        let pipeline = stored_by_ref(
            &state.store,
            "gitlab:gitlab.example.com:8443/30/pipeline/9113/success",
        )
        .await;
        let rollout = stored_by_ref(&state.store, "k8s:prod/Deployment/shop/payments/9").await;
        assert_eq!(merge.change_set_id, pipeline.change_set_id);
        assert_eq!(merge.change_set_id, rollout.change_set_id);
        assert_eq!(merge.actor, "ama");
    }

    fn github(event: &str, body: &Value, secret: Option<&str>) -> Request<Body> {
        use hmac::{Hmac, KeyInit, Mac};
        let body = body.to_string();
        let mut request = Request::post("/v1/webhooks/github")
            .header(header::CONTENT_TYPE, "application/json")
            .header("X-GitHub-Event", event)
            .header("X-GitHub-Delivery", "72d3162e-cc78-11e3-81ab-4c9367dc0958");
        if let Some(secret) = secret {
            let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
            mac.update(body.as_bytes());
            let hex = crate::api::pagerduty::hex(&mac.finalize().into_bytes());
            request = request.header("X-Hub-Signature-256", format!("sha256={hex}"));
        }
        request.body(Body::from(body)).unwrap()
    }

    async fn github_state() -> AppState {
        let mut state = AppState::new(memory_store().await, None);
        state.github_secret = Some("gh-secret".into());
        state
    }

    #[tokio::test]
    async fn github_hooks_need_the_right_signature() {
        let state = github_state().await;
        for secret in [None, Some("nope")] {
            let (status, body) = deliver(&state, github("push", &push_hook(), secret)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{secret:?}");
            assert_eq!(body["error"], "missing or wrong X-Hub-Signature-256");
        }
        let (status, body) = deliver(&state, github("push", &push_hook(), Some("gh-secret"))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body, json!({"accepted": 1, "duplicates": 0}));

        let off = AppState::new(memory_store().await, None);
        let (status, _) = deliver(&off, github("push", &push_hook(), Some("gh-secret"))).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn github_pings_and_other_events_are_accepted_without_storing() {
        let state = github_state().await;
        let ping = json!({"zen": "Keep it logically awesome.", "hook_id": 1});
        let (status, body) = deliver(&state, github("ping", &ping, Some("gh-secret"))).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(body, json!({"accepted": 0, "duplicates": 0}));
        let (status, _) = deliver(&state, github("push", &json!({}), Some("gh-secret"))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn github_push_and_rollout_are_one_change() {
        let state = github_state().await;
        deliver(&state, github("push", &push_hook(), Some("gh-secret"))).await;
        let rollout = incoming(
            Source::Kubernetes,
            "k8s:prod/Deployment/shop/payments/9",
            Some(SHA),
        );
        state
            .store
            .ingest(vec![rollout], time::OffsetDateTime::now_utc())
            .await
            .unwrap();
        let push = stored_by_ref(
            &state.store,
            &format!("github:github.com/1296269/push/{SHA}/72d3162e-cc78-11e3-81ab-4c9367dc0958"),
        )
        .await;
        let rollout = stored_by_ref(&state.store, "k8s:prod/Deployment/shop/payments/9").await;
        assert_eq!(push.change_set_id, rollout.change_set_id);
        assert_eq!(push.actor, "ama");
    }

    #[tokio::test]
    async fn github_push_to_any_branch_name_is_stored() {
        let state = github_state().await;
        let mut push = push_hook();
        push["ref"] = json!("refs/heads/token=hunter2hunter2");
        let (status, body) = deliver(&state, github("push", &push, Some("gh-secret"))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["accepted"], 1);
    }

    #[tokio::test]
    async fn github_unsigned_body_is_never_read() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let polled = Arc::new(AtomicBool::new(false));
        let request = |signature: &str| {
            let flag = Arc::clone(&polled);
            let unread = futures_util::stream::poll_fn(move |_| {
                flag.store(true, Ordering::SeqCst);
                std::task::Poll::Ready(None::<Result<axum::body::Bytes, std::io::Error>>)
            });
            Request::post("/v1/webhooks/github")
                .header("X-GitHub-Event", "push")
                .header("X-Hub-Signature-256", signature)
                .body(Body::from_stream(unread))
                .unwrap()
        };
        let (status, _) = deliver(&github_state().await, request("sha256=nope")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let off = AppState::new(memory_store().await, None);
        let (status, _) = deliver(&off, request(&format!("sha256={}", "0".repeat(64)))).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            !polled.load(Ordering::SeqCst),
            "body was read before the checks"
        );
    }
}
