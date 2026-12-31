//! `GET /v1/workloads/changes`: the change sets before one workload went
//! unhealthy, ranked as an alert's causes are, for a client's workload view.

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
    ranking::Cause,
    store::{Alert, HealthReport},
};

/// How far back to look for the workload's last time unhealthy.
const DEFAULT_SINCE: &str = "24h";

pub fn routes(state: &AppState) -> Router<AppState> {
    Router::new().route(
        "/v1/workloads/changes",
        get(changes).layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_reader,
        )),
    )
}

#[derive(Debug, Deserialize)]
struct Params {
    cluster: String,
    namespace: String,
    kind: String,
    name: String,
    since: Option<String>,
}

/// The workload's health as its agent last reported it.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct Health {
    status: String,
    text: String,
    #[serde(with = "time::serde::rfc3339")]
    since: OffsetDateTime,
}

#[derive(Debug, Serialize)]
struct Answer {
    /// Its last report, or none when its agent hasn't reported on it.
    health: Option<Health>,
    /// When it last went affected or failing within the lookback, and stayed
    /// so until it recovered or until now. The causes are ranked up to here,
    /// or up to now when it wasn't unhealthy.
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    unhealthy_since: Option<OffsetDateTime>,
    /// The window ranked: changes from `since` up to, not including, `until`.
    #[serde(with = "time::serde::rfc3339")]
    since: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    until: OffsetDateTime,
    causes: Vec<Cause>,
}

async fn changes(
    State(state): State<AppState>,
    Extension(reader): Extension<Reader>,
    params: Result<Query<Params>, QueryRejection>,
) -> Result<Json<Answer>, ApiError> {
    let Query(params) = params.map_err(|rejection| ApiError::bad_request(rejection.body_text()))?;
    let scope = reader.scope();
    // A workload the reader can't see answers as one Tidemark knows nothing
    // about.
    if !scope.sees_namespace(&params.cluster, &params.namespace) {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no workload with that name",
        ));
    }
    let now = OffsetDateTime::now_utc();
    let (lookback, _) = window(
        Some(params.since.as_deref().unwrap_or(DEFAULT_SINCE)),
        None,
        now,
    )?;
    let history = state.store.health_history(lookback, now).await?;
    let history: Vec<HealthReport> =
        super::at_most(history, crate::store::MAX_HEALTH_REPORTS, "health reports")?
            .into_iter()
            .filter(|r| {
                r.cluster == params.cluster
                    && r.namespace == params.namespace
                    && r.workload_kind == params.kind
                    && r.workload == params.name
            })
            .collect();
    let unhealthy_since = last_unhealthy(&history);
    let alert = Alert {
        source: "tidemark".to_owned(),
        fingerprint: String::new(),
        name: "workload unhealthy".to_owned(),
        summary: String::new(),
        severity: None,
        cluster: Some(params.cluster),
        namespace: Some(params.namespace),
        service: Some(
            history
                .last()
                .map_or_else(|| params.name.clone(), |r| r.service.clone()),
        ),
        aws_account: None,
        url: None,
        started_at: unhealthy_since.unwrap_or(now),
        ended_at: None,
    };
    let (since, until) = state.ranking.window(&alert);
    let changes = state.store.changes_between(since, until, scope).await?;
    let causes = state.ranking.rank(&alert, changes, &state.services);
    Ok(Json(Answer {
        health: history.last().map(|r| Health {
            status: r.status.clone(),
            text: r.text.clone(),
            since: r.at,
        }),
        unhealthy_since,
        since,
        until,
        causes,
    }))
}

/// The start of the workload's last unbroken run of affected or failing
/// reports, from its reports oldest first.
fn last_unhealthy(history: &[HealthReport]) -> Option<OffsetDateTime> {
    let unhealthy = |r: &HealthReport| matches!(r.status.as_str(), "affected" | "failing");
    let end = history.iter().rposition(unhealthy)?;
    let start = history[..=end]
        .iter()
        .rposition(|r| !unhealthy(r))
        .map_or(0, |i| i + 1);
    Some(history[start].at)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{
        body::Body,
        http::{Request, header},
    };
    use serde_json::json;
    use tidemark_core::{IncomingChange, Kind, Source, Target};
    use time::{Duration, format_description::well_known::Rfc3339};

    use super::*;
    use crate::{
        api::testing::send,
        auth::tests::{offline, session_cookie},
        store::tests::memory_store,
        teams::Teams,
    };

    fn report(status: &str, at: OffsetDateTime) -> HealthReport {
        HealthReport {
            cluster: "prod".into(),
            namespace: "shop".into(),
            workload_kind: "Deployment".into(),
            workload: "checkout".into(),
            service: "checkout".into(),
            status: status.into(),
            text: format!("{status} text"),
            at,
        }
    }

    fn change(namespace: &str, name: &str, at: OffsetDateTime) -> IncomingChange {
        IncomingChange {
            occurred_at: at,
            source: Source::Kubernetes,
            kind: Kind::Deploy,
            action: "update".into(),
            actor: "dana".into(),
            target: Target {
                cluster: Some("prod".into()),
                namespace: Some(namespace.into()),
                resource_type: Some("Deployment".into()),
                name: Some(name.into()),
                ..Target::default()
            },
            service: Some(name.into()),
            summary: format!("{name} image bumped"),
            diff: None,
            risk: Kind::Deploy.risk(),
            links: Vec::new(),
            raw_ref: format!("k8s:{namespace}/{name}/{}", at.unix_timestamp()),
            revisions: Vec::new(),
            found_late: false,
        }
    }

    fn get(query: &str) -> Request<Body> {
        Request::get(format!("/v1/workloads/changes?{query}"))
            .body(Body::empty())
            .unwrap()
    }

    const CHECKOUT: &str = "cluster=prod&namespace=shop&kind=Deployment&name=checkout";

    #[test]
    fn the_last_unhealthy_run_starts_at_its_first_report() {
        let t = |m| OffsetDateTime::UNIX_EPOCH + Duration::minutes(m);
        let history = [
            report("failing", t(0)),
            report("healthy", t(5)),
            report("affected", t(10)),
            report("failing", t(12)),
            report("healthy", t(20)),
        ];
        assert_eq!(last_unhealthy(&history), Some(t(10)));
        assert_eq!(last_unhealthy(&history[2..4]), Some(t(10)));
        assert_eq!(last_unhealthy(&history[1..2]), None);
        assert_eq!(last_unhealthy(&[]), None);
    }

    #[tokio::test]
    async fn changes_before_a_workload_failed_are_ranked() {
        let state = AppState::new(memory_store().await, None);
        // The store keeps milliseconds.
        let now = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap();
        let t = |minutes| now - Duration::minutes(minutes);
        state
            .store
            .record_health(&[report("healthy", t(60)), report("failing", t(10))])
            .await
            .unwrap();
        state
            .store
            .ingest(
                vec![
                    change("shop", "checkout", t(15)),
                    // After it failed, so not a cause.
                    change("shop", "cart", t(5)),
                ],
                now,
            )
            .await
            .unwrap();
        let (status, body) = send(state, get(CHECKOUT)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["health"]["status"], "failing");
        assert_eq!(
            body["unhealthy_since"],
            json!(t(10).format(&Rfc3339).unwrap())
        );
        let causes = body["causes"].as_array().unwrap();
        assert_eq!(causes.len(), 1, "{body}");
        assert_eq!(causes[0]["changes"][0]["summary"], "checkout image bumped");
        assert!(
            causes[0]["reasons"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["rule"] == "same_service"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn a_workload_never_reported_ranks_up_to_now() {
        let state = AppState::new(memory_store().await, None);
        let (status, body) = send(state.clone(), get(CHECKOUT)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["health"].is_null());
        assert!(body.get("unhealthy_since").is_none());
        let (status, _) = send(state, get("cluster=prod&namespace=shop")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_workload_outside_the_readers_teams_is_not_found() {
        let mut state = AppState::new(memory_store().await, None);
        let teams: Teams = serde_norway::from_str(
            "teams:\n  - {name: search, groups: [search-eng], clusters: {prod: [search]}}\n",
        )
        .unwrap();
        state.oidc = Some(Arc::new(offline(teams, "https://tm.example.com/")));
        let cookie = session_cookie(&state, "ana@example.com", &["search-eng"]).await;
        let mut request = get(CHECKOUT);
        request
            .headers_mut()
            .insert(header::COOKIE, cookie.parse().unwrap());
        let (status, _) = send(state, request).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
