//! `POST /v1/events`: agents and webhook bridges push batches of changes.
//! `POST /v1/actors`: agents name who made changes they sent earlier.

use std::{borrow::Cow, sync::Arc};

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Request, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::Response,
    routing::post,
};
use subtle::ConstantTimeEq;
use tidemark_core::{IncomingChange, Source, commit_sha};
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
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let ingester = authorize(&state, request.headers())?;
    request.extensions_mut().insert(ingester);
    Ok(next.run(request).await)
}

/// Who sent an agent's write.
#[derive(Debug, Clone)]
pub enum Ingester {
    /// The shared `--ingest-token`, which writes for every cluster.
    Shared,
    /// A cluster's own token, which writes for that cluster only.
    Cluster(Arc<str>),
}

/// The sources an agent sends. A cluster's token sends nothing else, so it
/// can't pose as GitHub, Terraform or CloudTrail.
const AGENT_SOURCES: [Source; 4] = [
    Source::Kubernetes,
    Source::Argocd,
    Source::Flux,
    Source::Helm,
];

/// The cluster an agent's change key names: every agent source starts its
/// `raw_ref` with `<scheme>:<cluster>/`.
fn ref_cluster(raw_ref: &str) -> Option<&str> {
    let (_, rest) = raw_ref.split_once(':')?;
    rest.split_once('/').map(|(cluster, _)| cluster)
}

/// Revision schemes the agent scopes to its cluster: `<scheme>:<cluster>/…`.
const CLUSTER_REVISIONS: [&str; 3] = ["argocd-sync:", "flux-apply:", "helm-release:"];

/// An image digest as the agent reads it from a pinned image: `sha256:<hex>`.
fn is_digest(revision: &str) -> bool {
    revision
        .strip_prefix("sha256:")
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl Ingester {
    /// Refuses a change a cluster's agent wouldn't send: from another source,
    /// naming an AWS resource, or naming another cluster in its target, key or
    /// cluster-scoped revisions.
    fn check_change(&self, change: &mut IncomingChange, what: &str) -> Result<(), ApiError> {
        if matches!(self, Self::Shared) {
            return Ok(());
        }
        let target = &change.target;
        if !AGENT_SOURCES.contains(&change.source)
            || target.aws_account.is_some()
            || target.region.is_some()
            || target.arn.is_some()
        {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                format!("{what}: a cluster's token sends only what its agent watches"),
            ));
        }
        self.check_cluster(target.cluster.as_deref(), what)?;
        // Keys are unique per source and the first writer wins, so a token must not
        // take a key that another cluster's change will arrive under.
        self.check_cluster(ref_cluster(&change.raw_ref), &format!("{what}'s raw_ref"))?;
        for revision in &change.revisions {
            if CLUSTER_REVISIONS
                .iter()
                .any(|scheme| revision.starts_with(scheme))
            {
                self.check_cluster(ref_cluster(revision), &format!("{what}'s revision"))?;
            }
        }
        // Keep only the revisions an agent sends: a commit, an image digest or
        // one of its own syncs. Another, such as a CI run's, would join that run.
        // Dropping rather than refusing keeps an agent from retrying forever.
        change.revisions.retain(|revision| {
            CLUSTER_REVISIONS
                .iter()
                .any(|scheme| revision.starts_with(scheme))
                || commit_sha(revision).is_some()
                || is_digest(revision)
        });
        Ok(())
    }

    /// Refuses a write that names a cluster other than the token's own.
    pub(super) fn check_cluster(&self, cluster: Option<&str>, what: &str) -> Result<(), ApiError> {
        match self {
            Self::Shared => Ok(()),
            Self::Cluster(own) if cluster == Some(&**own) => Ok(()),
            Self::Cluster(own) => Err(ApiError::new(
                StatusCode::FORBIDDEN,
                format!(
                    "{what} is for cluster {}, but this token writes for {own} only",
                    cluster.unwrap_or("none")
                ),
            )),
        }
    }
}

async fn ingest(
    State(state): State<AppState>,
    Extension(ingester): Extension<Ingester>,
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
        let what = format!("change {}", index + 1);
        ingester.check_change(change, &what)?;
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
    Extension(ingester): Extension<Ingester>,
    body: Result<Json<Vec<Attribution>>, JsonRejection>,
) -> Result<(StatusCode, Json<AttributeOutcome>), ApiError> {
    let Json(mut attributions) =
        body.map_err(|rejection| ApiError::new(rejection.status(), rejection.body_text()))?;
    if attributions.is_empty() || attributions.len() > MAX_BATCH {
        return Err(ApiError::bad_request(format!(
            "a batch holds 1 to {MAX_BATCH} actors, got {}",
            attributions.len()
        )));
    }
    for (index, attribution) in attributions.iter_mut().enumerate() {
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
        ingester.check_cluster(
            ref_cluster(&attribution.raw_ref),
            &format!("actor {position}"),
        )?;
        // As on POST /v1/events: a token in an actor is masked.
        if let Cow::Owned(actor) = state.redactor.redact_identifier(&attribution.actor) {
            attribution.actor = actor;
        }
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

/// The bearer token in `headers`, if any.
pub(super) fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|token| !token.is_empty())
}

fn authorize(state: &AppState, headers: &HeaderMap) -> Result<Ingester, ApiError> {
    let senders = state.senders.as_ref().filter(|s| s.has_clusters());
    if state.ingest_token.is_none() && senders.is_none() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "ingest is disabled; start the server with --senders-file or --ingest-token",
        ));
    }
    let token = bearer(headers);
    if let (Some(tokens), Some(token)) = (senders, token)
        && let Some(cluster) = tokens.cluster(token)
    {
        return Ok(Ingester::Cluster(cluster));
    }
    match &state.ingest_token {
        Some(expected) if bearer_matches(headers, expected) => Ok(Ingester::Shared),
        _ => Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "missing or wrong ingest token",
        )),
    }
}

#[cfg(test)]
pub(crate) mod tests {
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
            "ingest is disabled; start the server with --senders-file or --ingest-token"
        );

        let (status, body) = send(state(Some("dev")).await, post(&batch(1), None)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"], "missing or wrong ingest token");

        let (status, _) = send(state(Some("dev")).await, post(&batch(1), Some("nope"))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    /// A server with no shared token: `eu-token` writes for prod-eu-1, `dev-token` for dev.
    pub(crate) async fn bound_state() -> AppState {
        let mut state = AppState::new(memory_store().await, None);
        let text = format!(
            "clusters:\n  - name: prod-eu-1\n    token_sha256: {}\n  \
             - name: dev\n    token_sha256: {}\n",
            crate::auth::token_hash("eu-token"),
            crate::auth::token_hash("dev-token"),
        );
        let tokens = crate::senders::Senders::parse(&text).unwrap();
        state.senders = Some(std::sync::Arc::new(tokens));
        state
    }

    #[tokio::test]
    async fn a_cluster_token_writes_for_its_own_cluster_only() {
        let state = bound_state().await;
        let ours = incoming(
            Source::Kubernetes,
            "k8s:prod-eu-1/Deployment/shop/web/7",
            None,
        );
        let (status, body) = send(state.clone(), post(&json!([ours]), Some("eu-token"))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");

        let (status, body) = send(state.clone(), post(&json!([ours]), Some("dev-token"))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            body["error"],
            "change 1 is for cluster prod-eu-1, but this token writes for dev only"
        );

        // A dev change can't take the key prod's next change arrives under.
        let mut squat = incoming(
            Source::Kubernetes,
            "k8s:prod-eu-1/Deployment/shop/web/8",
            None,
        );
        squat.target.cluster = Some("dev".into());
        let (status, body) = send(state.clone(), post(&json!([squat]), Some("dev-token"))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            body["error"],
            "change 1's raw_ref is for cluster prod-eu-1, but this token writes for dev only"
        );

        let change = incoming(Source::Github, "gh:1", None);
        let (status, body) = send(state.clone(), post(&json!([change]), Some("eu-token"))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            body["error"],
            "change 1: a cluster's token sends only what its agent watches"
        );

        let (status, _) = send(state.clone(), post(&batch(1), Some("nope"))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let mut aws = incoming(
            Source::Kubernetes,
            "k8s:prod-eu-1/Deployment/shop/web/9",
            None,
        );
        aws.target.aws_account = Some("111122223333".into());
        let (status, _) = send(state.clone(), post(&json!([aws]), Some("eu-token"))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // A dev change can't join prod's Argo CD sync.
        let mut join = incoming(Source::Kubernetes, "k8s:dev/Deployment/shop/web/1", None);
        join.target.cluster = Some("dev".into());
        join.revisions = vec!["argocd-sync:prod-eu-1/argocd/shop/1798631880".into()];
        let (status, body) = send(state.clone(), post(&json!([join]), Some("dev-token"))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            body["error"],
            "change 1's revision is for cluster prod-eu-1, but this token writes for dev only"
        );
        // A CI run's revision is dropped, so the change can't join that run.
        let kept = vec![
            "argocd-sync:dev/argocd/shop/1798631880".to_owned(),
            "0123456789abcdef0123456789abcdef01234567".to_owned(),
            format!("sha256:{}", "a".repeat(64)),
        ];
        join.revisions = kept.clone();
        join.revisions
            .push("gitlab-pipeline:gitlab.example.com/42".into());
        join.revisions.push("github-run:acme/shop/7".into());
        let (status, body) = send(state.clone(), post(&json!([join]), Some("dev-token"))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let stored = stored_by_ref(&state.store, "k8s:dev/Deployment/shop/web/1").await;
        assert_eq!(stored.revisions, kept);
    }

    #[tokio::test]
    async fn a_cluster_token_names_actors_in_its_own_cluster_only() {
        let state = bound_state().await;
        let ours = json!([{"raw_ref": "k8s:prod-eu-1/Deployment/shop/web/7", "actor": "ana"}]);
        let (status, body) = send(state.clone(), post_actors(&ours, Some("eu-token"))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");

        let (status, body) = send(state.clone(), post_actors(&ours, Some("dev-token"))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            body["error"],
            "actor 1 is for cluster prod-eu-1, but this token writes for dev only"
        );

        let other = json!([{"raw_ref": "gl:1", "actor": "ana"}]);
        let (status, _) = send(state, post_actors(&other, Some("eu-token"))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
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
    async fn actors_are_masked_and_bounded_as_on_ingest() {
        let state = state(Some("dev")).await;
        send(state.clone(), post(&batch(1), Some("dev"))).await;
        let body = json!([
            {"raw_ref": "k8s:0", "actor": "deploy glpat-aaaaaaaaaaaaaaaaaaaa"},
            // Held until its change arrives, so it is cut before it is kept.
            {"raw_ref": "k8s:later", "actor": "a".repeat(5000)},
            // No stored change can have a raw_ref this long.
            {"raw_ref": format!("k8s:{}", "r".repeat(2000)), "actor": "alice"},
        ]);
        let (status, reply) = send(state.clone(), post_actors(&body, Some("dev"))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
        assert_eq!(
            reply,
            json!({"attributed": 1, "pending": 1, "unchanged": 0})
        );
        assert_eq!(
            stored_by_ref(&state.store, "k8s:0").await.actor,
            "deploy [redacted]"
        );
        let later = incoming(Source::Kubernetes, "k8s:later", None);
        send(state.clone(), post(&json!([later]), Some("dev"))).await;
        assert_eq!(
            stored_by_ref(&state.store, "k8s:later").await.actor.len(),
            1024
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
