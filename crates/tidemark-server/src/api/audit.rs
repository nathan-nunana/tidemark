//! `GET /v1/me`, who the reader is, and `GET /v1/audit`, the read audit
//! log, which only admins may see.

use axum::{
    Extension, Json, Router,
    extract::{Query, State, rejection::QueryRejection},
    http::StatusCode,
    middleware,
    routing::get,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{ApiError, changes::window};
use crate::{
    app::AppState,
    auth::{self, Reader},
    store::Read,
};

const DEFAULT_LIMIT: u32 = 200;
const MAX_LIMIT: u32 = 1000;

pub fn routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/me", get(auth::me))
        .route("/v1/audit", get(audit))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_reader,
        ))
}

#[derive(Debug, Deserialize)]
struct AuditParams {
    since: Option<String>,
    until: Option<String>,
    limit: Option<u32>,
}

#[derive(Debug, Serialize)]
struct ReadList {
    reads: Vec<Read>,
}

async fn audit(
    State(state): State<AppState>,
    Extension(reader): Extension<Reader>,
    params: Result<Query<AuditParams>, QueryRejection>,
) -> Result<Json<ReadList>, ApiError> {
    if !reader.is_admin() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only admins can read the audit log",
        ));
    }
    let Query(params) = params.map_err(|rejection| ApiError::bad_request(rejection.body_text()))?;
    let (since, until) = window(
        params.since.as_deref(),
        params.until.as_deref(),
        OffsetDateTime::now_utc(),
    )?;
    let limit = params.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    let reads = state.store.reads(since, until, limit).await?;
    Ok(Json(ReadList { reads }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{
        body::Body,
        http::{Request, StatusCode, header},
    };
    use serde_json::{Value, json};
    use tidemark_core::{IncomingChange, Source};
    use time::OffsetDateTime;

    use crate::{
        api::testing::send,
        app::AppState,
        auth::tests::{offline, session_cookie},
        store::tests::memory_store,
        teams::Teams,
    };

    const TEAMS: &str = r#"
admins: [platform]
teams:
  - name: payments
    groups: [payments-eng]
    clusters:
      prod: [payments]
    aws_accounts: ["111122223333"]
    gitlab: [payments]
agents:
  - name: holmes
    # The SHA-256 of "agent-token".
    token_sha256: eb47b9ce4840a5b3ea138b8691253b78035b9289d9014409067e9844c272ef99
    teams: [payments]
"#;

    fn change(source: Source, raw_ref: &str, target: &Value) -> IncomingChange {
        serde_json::from_value(json!({
            "occurred_at": "2026-12-30T02:14:07Z",
            "source": source,
            "kind": "deploy",
            "action": "update",
            "actor": "unknown",
            "target": target,
            "summary": raw_ref,
            "risk": 40,
            "raw_ref": raw_ref,
        }))
        .unwrap()
    }

    async fn signed_in_state() -> AppState {
        let store = memory_store().await;
        let changes = vec![
            change(
                Source::Kubernetes,
                "payments",
                &json!({"cluster": "prod", "namespace": "payments"}),
            ),
            change(
                Source::Kubernetes,
                "search",
                &json!({"cluster": "prod", "namespace": "search"}),
            ),
            change(
                Source::Kubernetes,
                "node",
                &json!({"cluster": "prod", "name": "node-1"}),
            ),
            change(
                Source::Kubernetes,
                "staging",
                &json!({"cluster": "staging", "namespace": "payments"}),
            ),
            change(
                Source::Cloudtrail,
                "our-account",
                &json!({"aws_account": "111122223333"}),
            ),
            change(
                Source::Cloudtrail,
                "other-account",
                &json!({"aws_account": "444455556666"}),
            ),
            change(
                Source::Gitlab,
                "our-project",
                &json!({"name": "payments/api"}),
            ),
            change(
                Source::Gitlab,
                "lookalike-project",
                &json!({"name": "payments-old/api"}),
            ),
        ];
        store
            .ingest(changes, OffsetDateTime::now_utc())
            .await
            .unwrap();
        let teams: Teams = serde_norway::from_str(TEAMS).unwrap();
        let mut state = AppState::new(store, None);
        state.oidc = Some(Arc::new(offline(teams, "https://tm.example.com/")));
        state
    }

    fn get(path: &str, cookie: Option<&str>) -> Request<Body> {
        let mut request = Request::get(path).header(header::HOST, "tm.example.com");
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        request.body(Body::empty()).unwrap()
    }

    fn summaries(body: &Value) -> Vec<&str> {
        let mut seen: Vec<&str> = body["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|change| change["summary"].as_str().unwrap())
            .collect();
        seen.sort_unstable();
        seen
    }

    const ALL: &str = "/v1/changes?since=2026-12-29T00:00:00Z&limit=1000";

    #[tokio::test]
    async fn a_user_scoped_to_one_namespace_cannot_see_another() {
        let state = signed_in_state().await;
        let cookie = session_cookie(&state, "ana@example.com", &["payments-eng"]).await;

        let (status, body) = send(state.clone(), get(ALL, Some(&cookie))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(summaries(&body), ["our-account", "our-project", "payments"]);

        // Asking for the other namespace by name finds nothing either.
        let (_, body) = send(
            state.clone(),
            get(&format!("{ALL}&namespace=search"), Some(&cookie)),
        )
        .await;
        assert_eq!(summaries(&body), Vec::<&str>::new());

        // Nor does fetching it by id.
        let admin = session_cookie(&state, "root@example.com", &["platform"]).await;
        let (_, everything) = send(state.clone(), get(ALL, Some(&admin))).await;
        assert_eq!(everything["changes"].as_array().unwrap().len(), 8);
        let search = everything["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|change| change["summary"] == "search")
            .unwrap();
        let (status, _) = send(
            state.clone(),
            get(
                &format!("/v1/changes/{}", search["id"].as_str().unwrap()),
                Some(&cookie),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_sql_scope_agrees_with_the_per_change_check() {
        let state = signed_in_state().await;
        let teams: Teams = serde_norway::from_str(TEAMS).unwrap();
        let scope = teams.access(&["payments-eng".to_owned()]).scope;
        let cookie = session_cookie(&state, "ana@example.com", &["payments-eng"]).await;
        let admin = session_cookie(&state, "root@example.com", &["platform"]).await;
        let (_, scoped) = send(state.clone(), get(ALL, Some(&cookie))).await;
        let (_, everything) = send(state, get(ALL, Some(&admin))).await;
        for change in everything["changes"].as_array().unwrap() {
            let event: tidemark_core::ChangeEvent = serde_json::from_value(change.clone()).unwrap();
            let listed = summaries(&scoped).contains(&event.summary.as_str());
            assert_eq!(scope.allows(&event), listed, "{}", event.summary);
        }
    }

    fn as_agent(path: &str, token: &str) -> Request<Body> {
        Request::get(path)
            .header(header::HOST, "tm.example.com")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    }

    #[tokio::test]
    async fn an_agent_token_reads_its_teams_scope_and_is_audited() {
        let state = signed_in_state().await;
        let cookie = session_cookie(&state, "ana@example.com", &["payments-eng"]).await;
        let (_, as_ana) = send(state.clone(), get(ALL, Some(&cookie))).await;
        let (status, as_holmes) = send(state.clone(), as_agent(ALL, "agent-token")).await;
        assert_eq!(status, StatusCode::OK, "{as_holmes}");
        assert_eq!(summaries(&as_holmes), summaries(&as_ana));

        let (status, _) = send(state.clone(), as_agent(ALL, "wrong-token")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = send(state.clone(), as_agent("/v1/audit", "agent-token")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "an agent is never an admin");

        let admin = session_cookie(&state, "root@example.com", &["platform"]).await;
        let (_, body) = send(state, get("/v1/audit", Some(&admin))).await;
        let readers: Vec<&str> = body["reads"]
            .as_array()
            .unwrap()
            .iter()
            .map(|read| read["reader"].as_str().unwrap())
            .collect();
        assert_eq!(
            readers.iter().filter(|&&r| r == "agent:holmes").count(),
            2,
            "{readers:?}"
        );
    }

    #[tokio::test]
    async fn a_user_in_no_team_sees_nothing() {
        let state = signed_in_state().await;
        let cookie = session_cookie(&state, "eve@example.com", &["marketing"]).await;
        let (status, body) = send(state.clone(), get(ALL, Some(&cookie))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(summaries(&body), Vec::<&str>::new());
        let (_, me) = send(state, get("/v1/me", Some(&cookie))).await;
        assert_eq!(
            me,
            json!({"signed_in": true, "name": "eve@example.com", "admin": false, "teams": []})
        );
    }

    #[tokio::test]
    async fn reads_need_a_session_and_pages_send_you_to_sign_in() {
        let state = signed_in_state().await;
        let (status, body) = send(state.clone(), get(ALL, None)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"], "sign in at /auth/login to read changes");

        let (status, _) = send(state.clone(), get(ALL, Some("tidemark_session=forged"))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = send(state.clone(), get("/v1/gaps", None)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let page = crate::app::router(state).oneshot_get("/changes").await;
        assert_eq!(page.status(), StatusCode::SEE_OTHER);
        assert_eq!(page.headers()[header::LOCATION], "/auth/login");
    }

    #[tokio::test]
    async fn reads_are_recorded_and_only_admins_read_the_log() {
        let state = signed_in_state().await;
        let cookie = session_cookie(&state, "ana@example.com", &["payments-eng"]).await;
        let admin = session_cookie(&state, "root@example.com", &["platform"]).await;

        send(
            state.clone(),
            get(&format!("{ALL}&namespace=search"), Some(&cookie)),
        )
        .await;
        let (status, body) = send(state.clone(), get("/v1/audit", Some(&cookie))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], "only admins can read the audit log");

        let (status, body) = send(state, get("/v1/audit", Some(&admin))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let reads: Vec<(&str, &str, u64)> = body["reads"]
            .as_array()
            .unwrap()
            .iter()
            .map(|read| {
                (
                    read["reader"].as_str().unwrap(),
                    read["path"].as_str().unwrap(),
                    read["status"].as_u64().unwrap(),
                )
            })
            .collect();
        assert!(
            reads.contains(&(
                "ana@example.com",
                "/v1/changes?since=2026-12-29T00:00:00Z&limit=1000&namespace=search",
                200
            )),
            "{reads:?}"
        );
        assert!(
            reads.contains(&("ana@example.com", "/v1/audit", 403)),
            "{reads:?}"
        );
    }

    #[tokio::test]
    async fn without_sign_in_the_local_reader_sees_all_on_loopback() {
        let state = AppState::new(memory_store().await, None);
        let request = Request::get("/v1/me")
            .header(header::HOST, "localhost:7800")
            .body(Body::empty())
            .unwrap();
        let (status, me) = send(state.clone(), request).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(me, json!({"signed_in": false, "admin": true, "teams": []}));

        let (status, _) = send(state, get("/v1/me", None)).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "a non-loopback Host is refused"
        );
    }

    trait OneshotGet {
        async fn oneshot_get(self, path: &str) -> axum::response::Response;
    }

    impl OneshotGet for axum::Router {
        async fn oneshot_get(self, path: &str) -> axum::response::Response {
            use tower::ServiceExt;
            self.oneshot(get(path, None)).await.unwrap()
        }
    }
}
