//! `POST /v1/heartbeat`, which agents send to say they are running, and
//! `GET /v1/gaps`, the times they weren't.

use axum::{
    Extension, Json, Router,
    extract::{Query, State, rejection::JsonRejection, rejection::QueryRejection},
    middleware,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{ApiError, changes::window, ingest::require_ingest_token};
use crate::{
    app::AppState,
    auth::{self, Reader},
    store::Gap,
};

/// Kubernetes object names are at most 253 bytes; a cluster name is no
/// longer in practice.
const MAX_CLUSTER_BYTES: usize = 253;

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
    body: Result<Json<Heartbeat>, JsonRejection>,
) -> Result<Json<HeartbeatReply>, ApiError> {
    let Json(Heartbeat { cluster, audit }) =
        body.map_err(|rejection| ApiError::new(rejection.status(), rejection.body_text()))?;
    if cluster.trim().is_empty() || cluster.len() > MAX_CLUSTER_BYTES {
        return Err(ApiError::bad_request(format!(
            "cluster must be 1 to {MAX_CLUSTER_BYTES} bytes"
        )));
    }
    let previous = state
        .store
        .heartbeat(
            &cluster,
            audit
                .map(|readers| {
                    readers
                        .into_iter()
                        .map(AuditReader::wire_name)
                        .collect::<Vec<_>>()
                })
                .as_deref(),
            OffsetDateTime::now_utc(),
        )
        .await?;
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

    use crate::{api::testing::send, app::AppState, store::tests::memory_store};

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
    async fn heartbeat_rejects_blank_cluster() {
        let state = AppState::new(memory_store().await, Some("dev".into()));
        let (status, body) = send(state, beat(" ", Some("dev"))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "cluster must be 1 to 253 bytes");
    }

    #[tokio::test]
    async fn gaps_endpoint_lists_window() {
        let store = memory_store().await;
        let now = OffsetDateTime::now_utc();
        let from = now - Duration::minutes(30);
        let to = now - Duration::minutes(1);
        store.heartbeat("prod", None, from).await.unwrap();
        store.heartbeat("prod", None, to).await.unwrap();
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
