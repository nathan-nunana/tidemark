//! `POST /v1/health-reports`, where agents send changes in workload health,
//! and `GET /v1/health-spans`, the times workloads were unhealthy, for the
//! Replay screen.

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
    store::HealthReport,
};

const MAX_BATCH: usize = 1000;
/// Kubernetes names are at most 253 bytes.
const MAX_NAME_BYTES: usize = 253;
/// Agents quote at most 200 characters of an Event message.
const MAX_TEXT_BYTES: usize = 1024;

/// `POST /v1/health-reports`, which the intake listener serves too.
pub fn report_routes(state: &AppState) -> Router<AppState> {
    Router::new().route(
        "/v1/health-reports",
        post(report).layer(middleware::from_fn_with_state(
            state.clone(),
            require_ingest_token,
        )),
    )
}

pub fn routes(state: &AppState) -> Router<AppState> {
    Router::new().route(
        "/v1/health-spans",
        get(spans).layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_reader,
        )),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Healthy,
    Affected,
    Failing,
    Gone,
}

impl Status {
    fn wire_name(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Affected => "affected",
            Self::Failing => "failing",
            Self::Gone => "gone",
        }
    }

    fn parse(stored: &str) -> Option<Self> {
        [Self::Healthy, Self::Affected, Self::Failing, Self::Gone]
            .into_iter()
            .find(|status| status.wire_name() == stored)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    cluster: String,
    namespace: String,
    workload_kind: WorkloadKind,
    workload: String,
    service: String,
    /// The app the workload is part of, from its `app.kubernetes.io/part-of` label.
    #[serde(default)]
    project: Option<String>,
    status: Status,
    text: String,
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
}

#[derive(Debug, Clone, Copy, Deserialize)]
enum WorkloadKind {
    Deployment,
    StatefulSet,
    DaemonSet,
}

impl WorkloadKind {
    fn name(self) -> &'static str {
        match self {
            Self::Deployment => "Deployment",
            Self::StatefulSet => "StatefulSet",
            Self::DaemonSet => "DaemonSet",
        }
    }
}

#[derive(Debug, Serialize)]
struct Stored {
    stored: usize,
}

async fn report(
    State(state): State<AppState>,
    Extension(ingester): Extension<Ingester>,
    body: Result<Json<Vec<Report>>, JsonRejection>,
) -> Result<(StatusCode, Json<Stored>), ApiError> {
    let Json(reports) =
        body.map_err(|rejection| ApiError::new(rejection.status(), rejection.body_text()))?;
    if reports.is_empty() || reports.len() > MAX_BATCH {
        return Err(ApiError::bad_request(format!(
            "a batch holds 1 to {MAX_BATCH} reports, got {}",
            reports.len()
        )));
    }
    let mut stored = Vec::with_capacity(reports.len());
    let now = OffsetDateTime::now_utc();
    for (index, report) in reports.into_iter().enumerate() {
        ingester.check_cluster(Some(&report.cluster), &format!("report {}", index + 1))?;
        let names = [
            &report.cluster,
            &report.namespace,
            &report.workload,
            &report.service,
        ];
        if names
            .into_iter()
            .chain(&report.project)
            .any(|name| name.trim().is_empty() || name.len() > MAX_NAME_BYTES)
            || report.text.len() > MAX_TEXT_BYTES
        {
            return Err(ApiError::bad_request(format!(
                "report {index}: names must be 1 to {MAX_NAME_BYTES} bytes \
                 and text at most {MAX_TEXT_BYTES}"
            )));
        }
        // Names are masked as a change's target is. Refusing one would let a
        // workload hide its health, and lose the rest of the batch with it.
        let name = |s: &str| state.redactor.redact_identifier(s).into_owned();
        stored.push(HealthReport {
            text: state.redactor.redact_str(&report.text).into_owned(),
            cluster: name(&report.cluster),
            namespace: name(&report.namespace),
            workload_kind: report.workload_kind.name().to_owned(),
            workload: name(&report.workload),
            service: name(&report.service),
            project: report.project.as_deref().map(name),
            status: report.status.wire_name().to_owned(),
            // A report from the future would stay the workload's latest
            // until that time came, hiding every real one after it.
            at: report.at.min(now),
        });
    }
    let stored = state.store.record_health(&stored).await?;
    Ok((StatusCode::ACCEPTED, Json(Stored { stored })))
}

#[derive(Debug, Deserialize)]
struct SpanParams {
    since: Option<String>,
    until: Option<String>,
}

/// Which workload a span or state is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct WorkloadRef {
    cluster: String,
    namespace: String,
    workload_kind: String,
    workload: String,
    service: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
}

/// A workload was affected or failing from `from` until `to`, or still is
/// when `to` is missing.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct Span {
    #[serde(flatten)]
    workload: WorkloadRef,
    status: Status,
    text: String,
    #[serde(with = "time::serde::rfc3339")]
    from: OffsetDateTime,
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    to: Option<OffsetDateTime>,
}

/// A workload's health at the end of the window.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct Current {
    #[serde(flatten)]
    workload: WorkloadRef,
    status: Status,
    text: String,
    #[serde(with = "time::serde::rfc3339")]
    since: OffsetDateTime,
}

#[derive(Debug, Serialize)]
struct SpanList {
    spans: Vec<Span>,
    workloads: Vec<Current>,
}

async fn spans(
    State(state): State<AppState>,
    Extension(reader): Extension<Reader>,
    params: Result<Query<SpanParams>, QueryRejection>,
) -> Result<Json<SpanList>, ApiError> {
    let Query(params) = params.map_err(|rejection| ApiError::bad_request(rejection.body_text()))?;
    let now = OffsetDateTime::now_utc();
    let (since, until) = window(params.since.as_deref(), params.until.as_deref(), now)?;
    let scope = reader.scope();
    if !scope.sees_anything() {
        return Ok(Json(list(&[], since)));
    }
    let history = state.store.health_history(since, until, scope).await?;
    let history = super::at_most(history, crate::store::MAX_HEALTH_REPORTS, "health reports")?;
    Ok(Json(list(&history, since)))
}

/// Turns reports ordered by workload and time into spans that overlap the
/// window from `since`, and each workload's last state.
fn list(history: &[HealthReport], since: OffsetDateTime) -> SpanList {
    let workload_of = |report: &HealthReport| WorkloadRef {
        cluster: report.cluster.clone(),
        namespace: report.namespace.clone(),
        workload_kind: report.workload_kind.clone(),
        workload: report.workload.clone(),
        service: report.service.clone(),
        project: report.project.clone(),
    };
    let same = |a: &HealthReport, b: &HealthReport| {
        a.cluster == b.cluster
            && a.namespace == b.namespace
            && a.workload_kind == b.workload_kind
            && a.workload == b.workload
    };
    let mut spans = Vec::new();
    let mut workloads = Vec::new();
    for (index, report) in history.iter().enumerate() {
        let Some(status) = Status::parse(&report.status) else {
            continue;
        };
        let next = history.get(index + 1).filter(|next| same(report, next));
        let to = next.map(|next| next.at);
        if matches!(status, Status::Affected | Status::Failing) && to.is_none_or(|to| to > since) {
            spans.push(Span {
                workload: workload_of(report),
                status,
                text: report.text.clone(),
                from: report.at,
                to,
            });
        }
        if next.is_none() && status != Status::Gone {
            workloads.push(Current {
                workload: workload_of(report),
                status,
                text: report.text.clone(),
                since: report.at,
            });
        }
    }
    SpanList { spans, workloads }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{
        body::Body,
        http::{Request, StatusCode, header},
    };
    use serde_json::{Value, json};
    use time::{Duration, format_description::well_known::Rfc3339};

    use super::*;
    use crate::{
        api::testing::send,
        auth::tests::{offline, session_cookie},
        store::tests::memory_store,
        teams::Teams,
    };

    fn report(
        namespace: &str,
        workload: &str,
        status: &str,
        text: &str,
        at: OffsetDateTime,
    ) -> Value {
        json!({
            "cluster": "prod",
            "namespace": namespace,
            "workload_kind": "Deployment",
            "workload": workload,
            "service": workload,
            "status": status,
            "text": text,
            "at": at.format(&Rfc3339).unwrap(),
        })
    }

    fn post(body: &Value) -> Request<Body> {
        Request::post("/v1/health-reports")
            .header(header::AUTHORIZATION, "Bearer dev")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    #[tokio::test]
    async fn a_report_from_the_future_is_stored_as_now() {
        let state = AppState::new(memory_store().await, Some("dev".into()));
        let now = OffsetDateTime::now_utc();
        let tomorrow = now + Duration::days(1);
        let failing = json!([report(
            "shop",
            "checkout",
            "failing",
            "0 of 3 ready",
            tomorrow
        )]);
        let (status, _) = send(state.clone(), post(&failing)).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        // A real report after it still counts.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let healthy = json!([report(
            "shop",
            "checkout",
            "healthy",
            "3 of 3 ready",
            OffsetDateTime::now_utc()
        )]);
        let (status, _) = send(state.clone(), post(&healthy)).await;
        assert_eq!(status, StatusCode::ACCEPTED);

        let request = Request::get("/v1/health-spans?since=1h")
            .body(Body::empty())
            .unwrap();
        let (_, body) = send(state, request).await;
        let span = &body["spans"][0];
        let from = OffsetDateTime::parse(span["from"].as_str().unwrap(), &Rfc3339).unwrap();
        assert!(from < tomorrow - Duration::hours(1), "{body}");
        assert!(
            span["to"].is_string(),
            "the healthy report ended it: {body}"
        );
    }

    #[tokio::test]
    async fn the_app_a_workload_is_part_of_comes_back_with_it() {
        let state = AppState::new(memory_store().await, Some("dev".into()));
        let now = OffsetDateTime::now_utc();
        let mut labelled = report("shop", "checkout", "failing", "0 of 3 ready", now);
        labelled["project"] = json!("storefront");
        let unlabelled = report("shop", "orders", "healthy", "2 of 2 ready", now);
        let (status, body) = send(state.clone(), post(&json!([labelled, unlabelled]))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");

        let request = Request::get("/v1/health-spans?since=1h")
            .body(Body::empty())
            .unwrap();
        let (_, body) = send(state.clone(), request).await;
        assert_eq!(body["spans"][0]["project"], "storefront", "{body}");
        let orders = body["workloads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["workload"] == "orders")
            .unwrap();
        assert!(orders.get("project").is_none(), "{body}");

        let mut blank = report("shop", "web", "healthy", "1 of 1 ready", now);
        blank["project"] = json!(" ");
        let (status, _) = send(state, post(&json!([blank]))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn reports_become_spans_and_repeats_are_skipped() {
        let state = AppState::new(memory_store().await, Some("dev".into()));
        let now = OffsetDateTime::now_utc();
        let t = |minutes| now - Duration::minutes(minutes);
        let batch = json!([
            report("shop", "checkout", "healthy", "3 of 3 ready", t(50)),
            report(
                "shop",
                "checkout",
                "failing",
                "0 of 3 ready: BackOff",
                t(30)
            ),
            report(
                "shop",
                "checkout",
                "failing",
                "0 of 3 ready: BackOff",
                t(29)
            ),
            report("shop", "checkout", "healthy", "3 of 3 ready", t(10)),
            report("shop", "orders", "affected", "1 of 2 ready", t(5)),
            report("shop", "legacy", "gone", "Deleted", t(4)),
        ]);
        let (status, body) = send(state.clone(), post(&batch)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["stored"], 5);

        let request = Request::get("/v1/health-spans?since=1h")
            .body(Body::empty())
            .unwrap();
        let (status, body) = send(state, request).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let spans: Vec<(&str, &str, bool)> = body["spans"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["workload"].as_str().unwrap(),
                    s["text"].as_str().unwrap(),
                    s.get("to").is_some(),
                )
            })
            .collect();
        assert_eq!(
            spans,
            [
                ("checkout", "0 of 3 ready: BackOff", true),
                ("orders", "1 of 2 ready", false),
            ]
        );
        let now: Vec<(&str, &str)> = body["workloads"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| {
                (
                    w["workload"].as_str().unwrap(),
                    w["status"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(now, [("checkout", "healthy"), ("orders", "affected")]);
    }

    #[tokio::test]
    async fn the_state_before_the_window_opens_it() {
        let state = AppState::new(memory_store().await, Some("dev".into()));
        let now = OffsetDateTime::now_utc();
        let batch = json!([report(
            "shop",
            "checkout",
            "failing",
            "0 of 1 ready",
            now - Duration::hours(5)
        )]);
        send(state.clone(), post(&batch)).await;
        let request = Request::get("/v1/health-spans?since=1h")
            .body(Body::empty())
            .unwrap();
        let (_, body) = send(state, request).await;
        assert_eq!(body["spans"].as_array().unwrap().len(), 1, "{body}");
        assert!(body["spans"][0].get("to").is_none());
    }

    #[tokio::test]
    async fn a_cluster_token_reports_for_its_own_cluster_only() {
        let state = crate::api::ingest::tests::bound_state().await;
        let batch = json!([report(
            "shop",
            "web",
            "healthy",
            "1 of 1 ready",
            OffsetDateTime::now_utc()
        )]);
        let request = Request::post("/v1/health-reports")
            .header(header::AUTHORIZATION, "Bearer dev-token")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(batch.to_string()))
            .unwrap();
        let (status, body) = send(state, request).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            body["error"],
            "report 1 is for cluster prod, but this token writes for dev only"
        );
    }

    #[tokio::test]
    async fn text_is_masked_and_bad_reports_are_refused() {
        let state = AppState::new(memory_store().await, Some("dev".into()));
        let now = OffsetDateTime::now_utc();
        let leaky = "0 of 1 ready: Failed: pull with token glpat-abcdefghijklmnopqrst failed";
        let (status, _) = send(
            state.clone(),
            post(&json!([report("shop", "web", "failing", leaky, now)])),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let request = Request::get("/v1/health-spans")
            .body(Body::empty())
            .unwrap();
        let (_, body) = send(state.clone(), request).await;
        let text = body["spans"][0]["text"].as_str().unwrap();
        assert!(!text.contains("glpat-abcdefghijklmnopqrst"), "{text}");

        let (status, _) = send(state.clone(), post(&json!([]))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let mut blank = report("shop", "", "healthy", "ok", now);
        let (status, _) = send(state.clone(), post(&json!([blank.clone()]))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        blank["workload"] = json!("web");
        blank["workload_kind"] = json!("Pod");
        let (status, _) = send(state.clone(), post(&json!([blank]))).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let mut named = report(
            "shop",
            "glpat-abcdefghijklmnopqrst",
            "failing",
            "0 of 1 ready",
            now,
        );
        named["service"] = json!("glpat-abcdefghijklmnopqrst");
        let (status, _) = send(state.clone(), post(&json!([named]))).await;
        assert_eq!(
            status,
            StatusCode::ACCEPTED,
            "a name with a credential is masked"
        );
        let request = Request::get("/v1/health-spans")
            .body(Body::empty())
            .unwrap();
        let (_, body) = send(state.clone(), request).await;
        assert!(!body.to_string().contains("glpat-abcdefghij"), "{body}");
        assert_eq!(
            body["workloads"].as_array().unwrap().len(),
            2,
            "its health is still recorded: {body}"
        );

        let request = Request::post("/v1/health-reports")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("[]"))
            .unwrap();
        assert_eq!(send(state, request).await.0, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn spans_follow_the_readers_namespaces() {
        let mut state = AppState::new(memory_store().await, Some("dev".into()));
        let teams: Teams = serde_norway::from_str(
            "teams:\n  - {name: payments, groups: [payments-eng], clusters: {prod: [payments]}}\n",
        )
        .unwrap();
        state.oidc = Some(Arc::new(offline(teams, "https://tm.example.com/")));
        let now = OffsetDateTime::now_utc();
        let batch = json!([
            report("payments", "checkout", "failing", "0 of 1 ready", now),
            report("search", "indexer", "failing", "0 of 1 ready", now),
        ]);
        send(state.clone(), post(&batch)).await;
        let cookie = session_cookie(&state, "ana@example.com", &["payments-eng"]).await;
        let request = Request::get("/v1/health-spans")
            .header(header::COOKIE, cookie)
            .body(Body::empty())
            .unwrap();
        let (status, body) = send(state, request).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let seen: Vec<&str> = body["spans"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["workload"].as_str().unwrap())
            .collect();
        assert_eq!(seen, ["checkout"]);
    }
}
