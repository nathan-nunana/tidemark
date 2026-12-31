//! `GET /v1/me`, who the reader is, `GET /v1/audit`, the read audit log,
//! and `GET /v1/agent-calls`, what agents asked through `tm mcp`. Only
//! admins may see the last two.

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
    store::{AgentRead, Read},
};

const DEFAULT_LIMIT: u32 = 200;
const MAX_LIMIT: u32 = 1000;
const DEFAULT_CALLS: u32 = 50;
const MAX_CALLS: u32 = 200;

pub fn routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/me", get(auth::me))
        .route("/v1/audit", get(audit))
        .route("/v1/agent-calls", get(agent_calls))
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

#[derive(Debug, Serialize)]
struct CallList {
    calls: Vec<Call>,
    /// More reads were in the window than were looked through, so older
    /// calls are missing.
    truncated: bool,
}

/// One MCP tool call: the reads it made, oldest first, and what each got.
#[derive(Debug, Serialize)]
struct Call {
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
    agent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool: Option<String>,
    reads: Vec<AgentReadView>,
}

#[derive(Debug, Serialize)]
struct AgentReadView {
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
    path: String,
    status: u16,
    /// The JSON answer, or null when it was too large to keep.
    answer: Option<serde_json::Value>,
    answer_bytes: usize,
}

/// Reads to look through for `limit` calls. A tool call makes at most a
/// few reads, so this rarely cuts a call short.
const READS_PER_CALL: u32 = 4;
/// One call id groups at most this many reads, made within `CALL_SPAN` of
/// its newest, so an agent can't fold its other reads into one entry.
const MAX_CALL_READS: usize = 10;
const CALL_SPAN: time::Duration = time::Duration::minutes(1);

async fn agent_calls(
    State(state): State<AppState>,
    Extension(reader): Extension<Reader>,
    params: Result<Query<AuditParams>, QueryRejection>,
) -> Result<Json<CallList>, ApiError> {
    if !reader.is_admin() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only admins can see what agents asked",
        ));
    }
    let Query(params) = params.map_err(|rejection| ApiError::bad_request(rejection.body_text()))?;
    let (since, until) = window(
        params.since.as_deref(),
        params.until.as_deref(),
        OffsetDateTime::now_utc(),
    )?;
    let limit = params.limit.unwrap_or(DEFAULT_CALLS);
    if !(1..=MAX_CALLS).contains(&limit) {
        return Err(ApiError::bad_request(format!(
            "limit must be between 1 and {MAX_CALLS}"
        )));
    }
    let cap = limit * READS_PER_CALL;
    let mut reads = state.store.agent_reads(since, until, cap + 1).await?;
    let truncated = reads.len() > cap as usize;
    reads.truncate(cap as usize);
    let (calls, full) = group(reads, limit as usize);
    Ok(Json(CallList {
        calls,
        truncated: truncated || full,
    }))
}

/// Reads grouped by agent and tool call, newest call first, and whether
/// older calls were left out to keep to `limit`. A read with no call is a
/// call of its own.
fn group(reads: Vec<(Read, AgentRead)>, limit: usize) -> (Vec<Call>, bool) {
    struct Entry {
        key: Option<(String, String)>,
        newest: OffsetDateTime,
        call: Call,
    }
    let mut entries: Vec<Entry> = Vec::new();
    let mut full = false;
    for (read, agent) in reads {
        let key = agent.call.map(|call| (read.reader.clone(), call));
        let view = AgentReadView {
            at: read.at,
            path: read.path,
            status: read.status,
            answer: agent
                .answer
                .and_then(|answer| serde_json::from_str(&answer).ok()),
            answer_bytes: agent.answer_bytes,
        };
        // Reads arrive newest first, so each earlier one goes in front of
        // the latest entry with its call id, while that entry has room.
        let open = entries.iter_mut().rev().find(|entry| {
            key.is_some()
                && entry.key == key
                && entry.call.reads.len() < MAX_CALL_READS
                && entry.newest - view.at <= CALL_SPAN
        });
        if let Some(entry) = open {
            entry.call.at = view.at;
            entry.call.reads.insert(0, view);
            continue;
        }
        if entries.len() == limit {
            full = true;
            continue;
        }
        let name = read.reader;
        entries.push(Entry {
            key,
            newest: view.at,
            call: Call {
                at: view.at,
                agent: name.strip_prefix("agent:").unwrap_or(&name).to_owned(),
                tool: agent.tool,
                reads: vec![view],
            },
        });
    }
    (entries.into_iter().map(|entry| entry.call).collect(), full)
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

    #[tokio::test]
    async fn a_read_that_cant_be_audited_is_not_answered() {
        let state = signed_in_state().await;
        let cookie = session_cookie(&state, "ana@example.com", &["payments-eng"]).await;
        let (status, body) = send(state.clone(), get(ALL, Some(&cookie))).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        state.store.break_read_audit().await;
        for request in [get(ALL, Some(&cookie)), as_agent(ALL, "agent-token")] {
            let (status, body) = send(state.clone(), request).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
            assert!(body.get("changes").is_none(), "{body}");
            assert!(
                body.to_string().contains("could not record this read"),
                "{body}"
            );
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
    async fn a_person_named_like_an_agent_is_recorded_with_their_subject() {
        let state = signed_in_state().await;
        let cookie = session_cookie(&state, "agent:holmes", &["payments-eng"]).await;
        let (status, _) = send(state.clone(), get(ALL, Some(&cookie))).await;
        assert_eq!(status, StatusCode::OK);

        let admin = session_cookie(&state, "root@example.com", &["platform"]).await;
        let (_, body) = send(state.clone(), get("/v1/audit", Some(&admin))).await;
        let read = body["reads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|read| read["path"] == ALL)
            .unwrap();
        assert_eq!(read["subject"], "sub-agent:holmes");
        let (_, calls) = send(state, get("/v1/agent-calls", Some(&admin))).await;
        assert_eq!(
            calls["calls"],
            json!([]),
            "a person's reads are not an agent's"
        );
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

    fn tool_call(path: &str, tool: &str, call: &str) -> Request<Body> {
        let mut request = as_agent(path, "agent-token");
        let headers = request.headers_mut();
        headers.insert("tidemark-tool", tool.parse().unwrap());
        headers.insert("tidemark-call", call.parse().unwrap());
        request
    }

    #[test]
    fn one_call_id_cant_swallow_an_agents_other_reads() {
        use time::macros::datetime;

        use crate::store::{AgentRead, Read};
        let read = |seconds: i64, call: &str| {
            (
                Read {
                    subject: None,
                    at: datetime!(2026-12-30 12:00 UTC) - time::Duration::seconds(seconds),
                    reader: "agent:holmes".into(),
                    path: format!("/v1/changes?n={seconds}"),
                    status: 200,
                },
                AgentRead {
                    tool: Some("list_changes".into()),
                    call: Some(call.into()),
                    answer: None,
                    answer_bytes: 0,
                },
            )
        };
        // Newest first: 12 reads under one id in 12 seconds, then the same
        // id again 5 minutes earlier.
        let mut reads: Vec<_> = (0..12).map(|s| read(s, "same")).collect();
        reads.push(read(300, "same"));
        let (calls, full) = super::group(reads.clone(), 10);
        let sizes: Vec<usize> = calls.iter().map(|call| call.reads.len()).collect();
        assert_eq!(sizes, [10, 2, 1]);
        assert!(!full);

        let (calls, full) = super::group(reads, 2);
        assert_eq!(calls.len(), 2);
        assert!(full, "older calls were left out");
    }

    #[tokio::test]
    async fn admins_see_each_tool_call_an_agent_made_with_its_answers() {
        let state = signed_in_state().await;
        let (_, answer) = send(state.clone(), tool_call(ALL, "list_changes", "c1")).await;
        send(
            state.clone(),
            tool_call("/v1/changes/01ARZ3NDEKTSV4RRFFQ69G5FAV", "get_change", "c2"),
        )
        .await;
        send(
            state.clone(),
            tool_call("/v1/alerts", "changes_before_alert", "c2"),
        )
        .await;
        // A person's reads and odd tags stay out of it.
        let cookie = session_cookie(&state, "ana@example.com", &["payments-eng"]).await;
        send(state.clone(), get(ALL, Some(&cookie))).await;
        send(state.clone(), tool_call("/v1/alerts", "Drop Table", "c3!")).await;

        let (status, body) = send(state.clone(), get("/v1/agent-calls", Some(&cookie))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (status, body) = send(state.clone(), as_agent("/v1/agent-calls", "agent-token")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

        let admin = session_cookie(&state, "root@example.com", &["platform"]).await;
        let (status, body) = send(state, get("/v1/agent-calls", Some(&admin))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["truncated"], false);
        let calls = body["calls"].as_array().unwrap();
        let shape: Vec<(Value, Vec<&str>)> = calls
            .iter()
            .map(|call| {
                let paths = call["reads"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|read| read["path"].as_str().unwrap())
                    .collect();
                (call["tool"].clone(), paths)
            })
            .collect();
        assert_eq!(
            shape,
            [
                (Value::Null, vec!["/v1/agent-calls"]),
                (Value::Null, vec!["/v1/alerts"]),
                (
                    json!("changes_before_alert"),
                    vec!["/v1/changes/01ARZ3NDEKTSV4RRFFQ69G5FAV", "/v1/alerts"]
                ),
                (json!("list_changes"), vec![ALL]),
            ],
            "newest call first, its reads oldest first, untagged reads alone, refusals too"
        );
        assert!(calls.iter().all(|call| call["agent"] == "holmes"));
        assert_eq!(calls[0]["reads"][0]["status"], 403);
        let read = &calls[3]["reads"][0];
        assert_eq!(read["answer"], answer, "the answer the agent got");
        assert_eq!(read["status"], 200);
        assert_eq!(calls[2]["reads"][0]["status"], 404);
        assert_eq!(
            calls[2]["reads"][0]["answer"]["error"],
            "no change with id 01ARZ3NDEKTSV4RRFFQ69G5FAV"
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
