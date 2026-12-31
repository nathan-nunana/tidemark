//! `POST /v1/heartbeat`, which agents send to say they are running, and
//! `GET /v1/gaps`, the times they weren't.

use axum::{
    Extension, Json, Router,
    extract::{Query, State, rejection::JsonRejection, rejection::QueryRejection},
    http::StatusCode,
    middleware,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{
    ApiError,
    changes::window,
    ingest::{Ingester, require_ingest_token},
};
use crate::{
    app::AppState,
    auth::{self, Reader},
    store::{AgentReport, Gap, TooManyClusters},
};

/// Kubernetes object names are at most 253 bytes; a cluster name is no
/// longer in practice.
const MAX_CLUSTER_BYTES: usize = 253;

/// An agent asks about 38 permissions, each named in well under 100 bytes.
const MAX_EXTRA_PERMISSIONS: usize = 64;
const MAX_PERMISSION_BYTES: usize = 100;

/// `POST /v1/heartbeat`, which the intake listener serves too.
pub fn heartbeat_routes(state: &AppState) -> Router<AppState> {
    Router::new().route(
        "/v1/heartbeat",
        post(heartbeat).layer(middleware::from_fn_with_state(
            state.clone(),
            require_ingest_token,
        )),
    )
}

pub fn routes(state: &AppState) -> Router<AppState> {
    Router::new().route(
        "/v1/gaps",
        get(gaps).layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_reader,
        )),
    )
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Heartbeat {
    cluster: String,
    /// The agent's audit log readers. Agents before this field send none.
    #[serde(default)]
    audit: Option<Vec<AuditReader>>,
    /// What the agent may do beyond reading what it watches, such as
    /// `patch deployments.apps`. `None` when it couldn't check, and from
    /// agents before this field.
    #[serde(default)]
    extra_permissions: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum AuditReader {
    Cloudwatch,
    Webhook,
}

impl AuditReader {
    fn wire_name(self) -> &'static str {
        match self {
            Self::Cloudwatch => "cloudwatch",
            Self::Webhook => "webhook",
        }
    }
}

#[derive(Debug, Serialize)]
struct HeartbeatReply {
    /// The agent's last heartbeat before this one, so it can report changes
    /// made since then.
    #[serde(with = "time::serde::rfc3339::option")]
    previous: Option<OffsetDateTime>,
}

async fn heartbeat(
    State(state): State<AppState>,
    Extension(ingester): Extension<Ingester>,
    body: Result<Json<Heartbeat>, JsonRejection>,
) -> Result<Json<HeartbeatReply>, ApiError> {
    let Json(Heartbeat {
        cluster,
        audit,
        extra_permissions,
    }) = body.map_err(|rejection| ApiError::new(rejection.status(), rejection.body_text()))?;
    if cluster.trim().is_empty() || cluster.len() > MAX_CLUSTER_BYTES {
        return Err(ApiError::bad_request(format!(
            "cluster must be 1 to {MAX_CLUSTER_BYTES} bytes"
        )));
    }
    ingester.check_cluster(Some(&cluster), "the heartbeat")?;
    if extra_permissions.as_ref().is_some_and(|extra| {
        extra.len() > MAX_EXTRA_PERMISSIONS
            || extra
                .iter()
                .any(|p| p.trim().is_empty() || p.len() > MAX_PERMISSION_BYTES)
    }) {
        return Err(ApiError::bad_request(format!(
            "extra_permissions takes at most {MAX_EXTRA_PERMISSIONS} names \
             of 1 to {MAX_PERMISSION_BYTES} bytes"
        )));
    }
    let report = AgentReport {
        audit: audit.map(|readers| {
            readers
                .into_iter()
                .map(|reader| reader.wire_name().to_owned())
                .collect()
        }),
        extra_permissions,
    };
    let previous = state
        .store
        .heartbeat(&cluster, &report, OffsetDateTime::now_utc())
        .await
        .map_err(|err| match err.downcast_ref::<TooManyClusters>() {
            Some(too_many) => ApiError::new(StatusCode::FORBIDDEN, too_many.to_string()),
            None => err.into(),
        })?;
    Ok(Json(HeartbeatReply { previous }))
}

#[derive(Debug, Deserialize)]
struct GapParams {
    since: Option<String>,
    until: Option<String>,
}

#[derive(Debug, Serialize)]
struct GapList {
    gaps: Vec<Gap>,
}

async fn gaps(
    State(state): State<AppState>,
    Extension(reader): Extension<Reader>,
    params: Result<Query<GapParams>, QueryRejection>,
) -> Result<Json<GapList>, ApiError> {
    let Query(params) = params.map_err(|rejection| ApiError::bad_request(rejection.body_text()))?;
    let now = OffsetDateTime::now_utc();
    let (since, until) = window(params.since.as_deref(), params.until.as_deref(), now)?;
    let mut gaps = state.store.gaps(since, until, now).await?;
    gaps.retain(|gap| reader.scope().sees_cluster(&gap.cluster));
    Ok(Json(GapList { gaps }))
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Request, StatusCode, header},
    };
    use serde_json::json;
    use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

    use crate::{
        api::testing::send,
        app::AppState,
        store::{AgentReport, MAX_CLUSTERS, tests::memory_store},
    };

    fn beat(cluster: &str, token: Option<&str>) -> Request<Body> {
        let mut request =
            Request::post("/v1/heartbeat").header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        request
            .body(Body::from(json!({ "cluster": cluster }).to_string()))
            .unwrap()
    }

    #[tokio::test]
    async fn heartbeat_requires_ingest_token() {
        let state = AppState::new(memory_store().await, Some("dev".into()));
        let (status, _) = send(state.clone(), beat("prod", None)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, body) = send(state.clone(), beat("prod", Some("dev"))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "previous": null }));

        let (_, body) = send(state, beat("prod", Some("dev"))).await;
        assert!(body["previous"].is_string(), "{body}");
    }

    #[tokio::test]
    async fn a_cluster_token_beats_for_its_own_cluster_only() {
        let state = crate::api::ingest::tests::bound_state().await;
        let (status, _) = send(state.clone(), beat("dev", Some("dev-token"))).await;
        assert_eq!(status, StatusCode::OK);

        let (status, body) = send(state, beat("prod-eu-1", Some("dev-token"))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            body["error"],
            "the heartbeat is for cluster prod-eu-1, but this token writes for dev only"
        );
    }

    #[tokio::test]
    async fn heartbeats_add_at_most_max_clusters() {
        let store = memory_store().await;
        let now = OffsetDateTime::now_utc();
        for n in 0..MAX_CLUSTERS {
            store
                .heartbeat(&format!("c{n}"), &AgentReport::default(), now)
                .await
                .unwrap();
        }
        let state = AppState::new(store, Some("dev".into()));
        let (status, body) = send(state.clone(), beat("one-too-many", Some("dev"))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            body["error"],
            "Tidemark already has 1000 clusters, so a heartbeat can't add another"
        );
        // Clusters it already has keep beating.
        let (status, _) = send(state, beat("c7", Some("dev"))).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn heartbeat_rejects_blank_cluster() {
        let state = AppState::new(memory_store().await, Some("dev".into()));
        let (status, body) = send(state, beat(" ", Some("dev"))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "cluster must be 1 to 253 bytes");
    }

    #[tokio::test]
    async fn heartbeat_bounds_extra_permissions() {
        let state = AppState::new(memory_store().await, Some("dev".into()));
        let beat = |extra: serde_json::Value| {
            Request::post("/v1/heartbeat")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer dev")
                .body(Body::from(
                    json!({ "cluster": "prod", "extra_permissions": extra }).to_string(),
                ))
                .unwrap()
        };
        let (status, _) = send(state.clone(), beat(json!(["get secrets"]))).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = send(state.clone(), beat(json!([""]))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = send(state.clone(), beat(json!(["x".repeat(101)]))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = send(state, beat(json!(vec!["get secrets"; 65]))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn gaps_endpoint_lists_window() {
        let store = memory_store().await;
        let now = OffsetDateTime::now_utc();
        let from = now - Duration::minutes(30);
        let to = now - Duration::minutes(1);
        store
            .heartbeat("prod", &AgentReport::default(), from)
            .await
            .unwrap();
        store
            .heartbeat("prod", &AgentReport::default(), to)
            .await
            .unwrap();
        let state = AppState::new(store, None);

        let request = Request::get("/v1/gaps?since=1h")
            .body(Body::empty())
            .unwrap();
        let (status, body) = send(state.clone(), request).await;
        assert_eq!(status, StatusCode::OK);
        let gap = &body["gaps"][0];
        assert_eq!(gap["cluster"], "prod");
        let parse =
            |v: &serde_json::Value| OffsetDateTime::parse(v.as_str().unwrap(), &Rfc3339).unwrap();
        assert_eq!(parse(&gap["from"]).unix_timestamp(), from.unix_timestamp());
        assert_eq!(parse(&gap["to"]).unix_timestamp(), to.unix_timestamp());
        assert_eq!(body["gaps"].as_array().unwrap().len(), 1);

        let until = (now - Duration::minutes(40)).format(&Rfc3339).unwrap();
        let request = Request::get(format!("/v1/gaps?since=2h&until={until}"))
            .body(Body::empty())
            .unwrap();
        let (_, body) = send(state.clone(), request).await;
        assert_eq!(body, json!({ "gaps": [] }));

        let request = Request::get("/v1/gaps")
            .header(header::HOST, "evil.example")
            .body(Body::empty())
            .unwrap();
        let (status, _) = send(state, request).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
}
