//! `POST /v1/webhooks/gitlab` and `POST /v1/webhooks/github`: GitLab's and
//! GitHub's webhooks, on the intake listener.

use axum::{
    Extension, Json, Router,
    body::Body,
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
    senders::Bound,
    store::{IngestError, IngestOutcome},
    teams::covers,
};
use std::time::Duration;

use tidemark_core::IncomingChange;
use tokio::sync::{Semaphore, SemaphorePermit};

/// GitLab sends the webhook's secret token in this header.
const TOKEN_HEADER: &str = "x-gitlab-token";
/// GitHub signs each body with the webhook's secret in this header.
const SIGNATURE_HEADER: &str = "x-hub-signature-256";
const EVENT_HEADER: &str = "x-github-event";
const DELIVERY_HEADER: &str = "x-github-delivery";
const MAX_BODY_BYTES: usize = 5 * 1024 * 1024;
/// GitHub sends webhook bodies of up to 25 MB.
const MAX_GITHUB_BODY_BYTES: usize = 25 * 1024 * 1024;

/// GitLab's routes, whose token is checked before the body is read.
pub fn routes(state: &AppState) -> Router<AppState> {
    gitlab_routes(state).layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

/// GitHub's route, whose signature can only be checked once the whole body
/// has arrived.
pub fn github_routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/webhooks/github", post(github))
        .route_layer(middleware::from_fn_with_state(state.clone(), guard_github))
}

/// Bytes of GitHub deliveries held at once, unchecked ones included. The
/// signature covers the whole body, so each is held until it has all
/// arrived; this bounds that memory by what senders really sent.
const GITHUB_BUDGET_BYTES: u32 = 64 * 1024 * 1024;
/// GitHub gives up on a delivery after 10 seconds, so a slower one isn't
/// GitHub's.
const GITHUB_DELIVERY_TIME: Duration = Duration::from_secs(10);

/// Checks what it can before the body is read: GitHub webhooks are on and
/// the signature header is well formed. Anyone can forge a well-formed
/// header; the handler checks the signature itself.
async fn guard_github(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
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
    if well_formed {
        Ok(next.run(request).await)
    } else {
        Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "missing or wrong X-Hub-Signature-256",
        ))
    }
}

/// Reads a GitHub body, taking its bytes from the shared budget as they
/// arrive, so a slow sender holds only what it has sent. The permit returns
/// the bytes when dropped.
async fn read_github_body(mut body: Body) -> Result<(Vec<u8>, SemaphorePermit<'static>), ApiError> {
    use axum::body::HttpBody;
    static BUDGET: Semaphore = Semaphore::const_new(GITHUB_BUDGET_BYTES as usize);
    let busy = || {
        tracing::warn!("GitHub deliveries are over their memory budget; refused one");
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "too many deliveries at once; redeliver this one from GitHub",
        )
    };
    let mut held = BUDGET.try_acquire_many(0).map_err(|_| busy())?;
    let mut bytes = Vec::new();
    while let Some(frame) =
        std::future::poll_fn(|cx| std::pin::Pin::new(&mut body).poll_frame(cx)).await
    {
        let frame = frame.map_err(|err| ApiError::bad_request(err.to_string()))?;
        let Ok(chunk) = frame.into_data() else {
            continue;
        };
        if bytes.len() + chunk.len() > MAX_GITHUB_BODY_BYTES {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "longer than GitHub's 25 MB",
            ));
        }
        let size = u32::try_from(chunk.len()).map_err(|_| busy())?;
        held.merge(BUDGET.try_acquire_many(size).map_err(|_| busy())?);
        bytes.extend_from_slice(&chunk);
    }
    Ok((bytes, held))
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

/// The hook a secret from the senders file belongs to, or `None` for the
/// shared `--gitlab-webhook-secret`, which sends for any project.
type GitlabSender = Option<Bound>;

async fn require_gitlab_secret(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let senders = state.senders.as_ref().filter(|s| s.has_gitlab());
    if state.gitlab_secret.is_none() && senders.is_none() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "GitLab webhooks are off; start the server with --senders-file or \
             --gitlab-webhook-secret",
        ));
    }
    let presented = request
        .headers()
        .get(TOKEN_HEADER)
        .map(axum::http::HeaderValue::as_bytes)
        .filter(|token| !token.is_empty());
    let bound = senders
        .zip(presented.and_then(|token| std::str::from_utf8(token).ok()))
        .and_then(|(s, secret)| s.gitlab(secret));
    let shared = || {
        state.gitlab_secret.as_ref().is_some_and(|expected| {
            presented.is_some_and(|token| bool::from(token.ct_eq(expected.as_bytes())))
        })
    };
    let sender: GitlabSender = match bound {
        Some(bound) => Some(bound),
        None if shared() => None,
        None => {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "missing or wrong X-Gitlab-Token",
            ));
        }
    };
    request.extensions_mut().insert(sender);
    Ok(next.run(request).await)
}

async fn gitlab(
    State(state): State<AppState>,
    Extension(sender): Extension<GitlabSender>,
    body: Result<Json<Hook>, JsonRejection>,
) -> Result<(StatusCode, Json<IngestOutcome>), ApiError> {
    let Json(hook) =
        body.map_err(|rejection| ApiError::new(rejection.status(), rejection.body_text()))?;
    let now = OffsetDateTime::now_utc();
    if sender.is_some() && !hook.url_matches_path() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "the project's web_url doesn't match its path_with_namespace",
        ));
    }
    let changes = Gitlab.collect(hook, now);
    // A hook's secret sends for its own groups and projects only. Keys and
    // pipeline references carry the same path, so it can't borrow another's.
    if let Some(bound) = &sender {
        for change in &changes {
            let path = change.target.name.as_deref().unwrap_or_default();
            if !bound.allowed.iter().any(|allowed| covers(allowed, path)) {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    format!(
                        "{} sends for {} only, not {path}",
                        bound.name,
                        list(&bound.allowed)
                    ),
                ));
            }
        }
    }
    store(&state, changes, now).await
}

fn list(items: &std::collections::BTreeSet<String>) -> String {
    items.iter().cloned().collect::<Vec<_>>().join(", ")
}

/// GitHub's webhooks. The signature is checked before the body is parsed, and
/// events Tidemark doesn't use are accepted and ignored, so GitHub doesn't
/// mark the hook as failing.
async fn github(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<IngestOutcome>), ApiError> {
    let (body, _held) = tokio::time::timeout(GITHUB_DELIVERY_TIME, read_github_body(body))
        .await
        .map_err(|_| ApiError::new(StatusCode::REQUEST_TIMEOUT, "the delivery took too long"))??;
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
    async fn a_hooks_secret_sends_for_its_own_paths_only() {
        let senders = |paths: &str| {
            let text = format!(
                "gitlab:\n  - name: shop-hook\n    secret_sha256: {}\n    paths: {paths}\n",
                crate::auth::token_hash("shop-secret")
            );
            Some(std::sync::Arc::new(
                crate::senders::Senders::parse(&text).unwrap(),
            ))
        };
        let mut state = AppState::new(memory_store().await, None);
        state.senders = senders("[shop]");
        let (status, body) = deliver(&state, hook(&merge_hook(), Some("shop-secret"))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");

        state.senders = senders("[search, shop-legacy]");
        let (status, body) = deliver(&state, hook(&merge_hook(), Some("shop-secret"))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            body["error"],
            "shop-hook sends for search, shop-legacy only, not shop/payments"
        );
        let (status, _) = deliver(&state, hook(&merge_hook(), Some("hook-secret"))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // An allowed path can't carry another project's page.
        state.senders = senders("[shop]");
        let mut borrowed = merge_hook();
        borrowed["project"]["web_url"] = json!("https://gitlab.example.com:8443/search/api");
        let (status, body) = deliver(&state, hook(&borrowed, Some("shop-secret"))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            body["error"],
            "the project's web_url doesn't match its path_with_namespace"
        );
    }

    #[tokio::test]
    async fn keys_and_pipelines_carry_the_project_path() {
        let state = state().await;
        let (status, body) =
            deliver(&state, hook(&pipeline_hook("success"), Some("hook-secret"))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let stored = stored_by_ref(
            &state.store,
            "gitlab:gitlab.example.com:8443/shop/payments/pipeline/9113/success",
        )
        .await;
        assert!(
            stored
                .revisions
                .contains(&"gitlab-pipeline:gitlab.example.com:8443/shop/payments/9113".to_owned()),
            "{:?}",
            stored.revisions
        );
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
        assert_eq!(body, json!({"status": "ok"}), "no version");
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
            "gitlab:gitlab.example.com:8443/shop/payments/merge_request/16/merge",
        )
        .await;
        let pipeline = stored_by_ref(
            &state.store,
            "gitlab:gitlab.example.com:8443/shop/payments/pipeline/9113/success",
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

    #[tokio::test]
    async fn github_bodies_over_githubs_limit_are_refused() {
        let chunk = axum::body::Bytes::from(vec![b' '; 1024 * 1024]);
        let chunks =
            futures_util::stream::iter(std::iter::repeat_n(chunk, 26).map(Ok::<_, std::io::Error>));
        let request = Request::post("/v1/webhooks/github")
            .header("X-GitHub-Event", "push")
            .header("X-Hub-Signature-256", format!("sha256={}", "0".repeat(64)))
            .body(Body::from_stream(chunks))
            .unwrap();
        let (status, _) = deliver(&github_state().await, request).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    }
}
