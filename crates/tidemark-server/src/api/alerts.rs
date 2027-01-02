//! `POST /v1/alerts`, where Alertmanager and Grafana send alerts,
//! `GET /v1/alerts`, the alerts firing in a window, for the Replay screen,
//! and `/v1/alerts/{id}/findings`, what people and agents recorded about an
//! alert afterwards.
//!
//! Grafana's webhook sends Alertmanager's format with a few more fields, so
//! one shape reads both. Only the labels ranking reads are kept.

use std::{collections::BTreeMap, str::FromStr};

use axum::{
    Extension, Json, Router,
    extract::{
        DefaultBodyLimit, Path, Query, Request, State, rejection::JsonRejection,
        rejection::PathRejection, rejection::QueryRejection,
    },
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use ulid::Ulid;

use super::{ApiError, changes::window, ingest::bearer_matches};
use crate::{
    app::AppState,
    auth::{self, Reader},
    ranking::Cause,
    store::{Alert, Finding, StoredAlert},
    teams::Scope,
};

const MAX_BODY_BYTES: usize = 1024 * 1024;
const MAX_ALERTS: usize = 1000;
pub(super) const MAX_NAME_BYTES: usize = 253;
pub(super) const MAX_SUMMARY_CHARS: usize = 1024;
const MAX_URL_BYTES: usize = 2048;
/// The longest cause or resolution someone may write.
const MAX_FINDING_CHARS: usize = 2000;
/// Labels that can name the service an alert is about, in order.
const SERVICE_LABELS: [&str; 3] = ["service", "app_kubernetes_io_name", "app"];
/// Prometheus Operator labels every series it scrapes with the target's
/// `endpoint` and `service`, so on such an alert `service` names the exporter
/// that reported it, such as kube-state-metrics or node-exporter. Its service
/// comes from the workload kube-state-metrics names instead, if any. So does
/// an alert about a pod's container, as some rules sum without `endpoint` but
/// keep the reporting target's `service`, such as the kubelet's.
const SCRAPED_SERVICE_LABELS: [&str; 3] = ["deployment", "statefulset", "daemonset"];

/// `POST /v1/alerts`, which the intake listener serves too.
pub fn receive_routes(state: &AppState) -> Router<AppState> {
    Router::new().route("/v1/alerts", receive(state))
}

/// `GET /v1/alerts` and `GET /v1/alerts/{id}/causes` for readers, and
/// `POST` as on the intake listener.
pub fn routes(state: &AppState) -> Router<AppState> {
    let reader = || middleware::from_fn_with_state(state.clone(), auth::require_reader);
    Router::new()
        .route(
            "/v1/alerts",
            get(list).layer(reader()).merge(receive(state)),
        )
        .route("/v1/alerts/{id}/causes", get(causes).layer(reader()))
        .route(
            "/v1/alerts/{id}/findings",
            get(findings).post(record_finding).layer(reader()),
        )
}

fn receive(state: &AppState) -> axum::routing::MethodRouter<AppState> {
    post(record)
        .layer::<_, std::convert::Infallible>(middleware::from_fn_with_state(
            state.clone(),
            require_alert_token,
        ))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

async fn require_alert_token(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let Some(expected) = &state.alert_token else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "alerts are off; start the server with --alert-token",
        ));
    };
    if bearer_matches(request.headers(), expected) {
        Ok(next.run(request).await)
    } else {
        Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "missing or wrong alert token",
        ))
    }
}

/// An Alertmanager or Grafana webhook notification.
#[derive(Debug, Deserialize)]
struct Notification {
    alerts: Vec<Incoming>,
    /// Only Grafana sends it.
    #[serde(rename = "orgId")]
    org_id: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Incoming {
    status: String,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    #[serde(default)]
    annotations: BTreeMap<String, String>,
    #[serde(with = "time::serde::rfc3339")]
    starts_at: OffsetDateTime,
    /// Firing alerts carry a zero time or one in the future.
    #[serde(default, with = "time::serde::rfc3339::option")]
    ends_at: Option<OffsetDateTime>,
    #[serde(rename = "generatorURL")]
    generator_url: Option<String>,
    fingerprint: String,
}

#[derive(Debug, Serialize)]
struct Recorded {
    stored: u64,
}

async fn record(
    State(state): State<AppState>,
    body: Result<Json<Notification>, JsonRejection>,
) -> Result<(StatusCode, Json<Recorded>), ApiError> {
    let Json(notification) =
        body.map_err(|rejection| ApiError::new(rejection.status(), rejection.body_text()))?;
    if notification.alerts.is_empty() || notification.alerts.len() > MAX_ALERTS {
        return Err(ApiError::bad_request(format!(
            "a notification holds 1 to {MAX_ALERTS} alerts, got {}",
            notification.alerts.len()
        )));
    }
    let source = if notification.org_id.is_some() {
        "grafana"
    } else {
        "alertmanager"
    };
    let alerts = notification
        .alerts
        .into_iter()
        .enumerate()
        .map(|(index, incoming)| {
            alert(&state, source, incoming)
                .map_err(|err| ApiError::bad_request(format!("alert {}: {err}", index + 1)))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let stored = state.store.record_alerts(&alerts).await?;
    Ok((StatusCode::ACCEPTED, Json(Recorded { stored })))
}

/// The stored form of an alert: names masked as a change's target is, free
/// text masked and cut, and every other label dropped.
fn alert(state: &AppState, source: &str, incoming: Incoming) -> Result<Alert, String> {
    if incoming.fingerprint.is_empty() || incoming.fingerprint.len() > 64 {
        return Err("fingerprint must be 1 to 64 bytes".into());
    }
    if incoming.status != "firing" && incoming.status != "resolved" {
        return Err(format!(
            "status must be firing or resolved, not {:?}",
            incoming.status
        ));
    }
    let name_of = |value: &String| -> Result<String, String> {
        if value.trim().is_empty() || value.len() > MAX_NAME_BYTES {
            return Err(format!("labels must be 1 to {MAX_NAME_BYTES} bytes"));
        }
        Ok(state.redactor.redact_identifier(value).into_owned())
    };
    let label = |key: &str| incoming.labels.get(key).map(name_of).transpose();
    let name = label("alertname")?.unwrap_or_else(|| "Unnamed alert".to_owned());
    let summary = ["summary", "description"]
        .iter()
        .find_map(|key| incoming.annotations.get(*key))
        .filter(|text| !text.trim().is_empty())
        .map_or_else(
            || name.clone(),
            |text| masked_text(state, text, MAX_SUMMARY_CHARS),
        );
    let labels = &incoming.labels;
    let scraped = labels.contains_key("endpoint")
        || (labels.contains_key("pod") && labels.contains_key("container"));
    let service_labels: &[&str] = if scraped {
        &SCRAPED_SERVICE_LABELS
    } else {
        &SERVICE_LABELS
    };
    let service = service_labels
        .iter()
        .find_map(|key| incoming.labels.get(*key))
        .map(name_of)
        .transpose()?;
    // A start dated ahead counts from now, so retention still reaches it.
    let started_at = incoming.starts_at.min(OffsetDateTime::now_utc());
    let url = web_address(state, incoming.generator_url);
    Ok(Alert {
        source: source.to_owned(),
        fingerprint: incoming.fingerprint,
        severity: label("severity")?,
        cluster: label("cluster")?,
        namespace: label("namespace")?,
        aws_account: label("aws_account")?,
        service,
        url,
        name,
        summary,
        ended_at: (incoming.status == "resolved")
            .then_some(incoming.ends_at)
            .flatten()
            .map(|ended| ended.max(started_at)),
        started_at,
    })
}

/// Free text with credentials masked, trimmed and cut to `max` characters.
pub(super) fn masked_text(state: &AppState, text: &str, max: usize) -> String {
    state
        .redactor
        .redact_str(text.trim())
        .chars()
        .take(max)
        .collect()
}

/// A link back to the alerting tool. The page links to it, so only web
/// addresses are kept.
pub(super) fn web_address(state: &AppState, url: Option<String>) -> Option<String> {
    url.filter(|url| {
        url.len() <= MAX_URL_BYTES && (url.starts_with("https://") || url.starts_with("http://"))
    })
    .map(|url| state.redactor.redact_str(&url).into_owned())
}

#[derive(Debug, Deserialize)]
struct ListParams {
    since: Option<String>,
    until: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct Listed {
    id: i64,
    source: String,
    name: String,
    summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    severity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cluster: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    namespace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    service: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    aws_account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    started_at: OffsetDateTime,
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    ended_at: Option<OffsetDateTime>,
    /// The latest finding recorded about it, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    finding: Option<ShownFinding>,
}

/// A finding as the API gives it.
#[derive(Debug, Serialize)]
pub(super) struct ShownFinding {
    #[serde(skip_serializing_if = "Option::is_none")]
    cause_change: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cause: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution: Option<String>,
    recorded_by: String,
    #[serde(with = "time::serde::rfc3339")]
    recorded_at: OffsetDateTime,
}

impl From<Finding> for ShownFinding {
    fn from(finding: Finding) -> Self {
        Self {
            cause_change: finding.cause_change,
            cause: finding.cause,
            resolution: finding.resolution,
            recorded_by: finding.recorded_by,
            recorded_at: finding.recorded_at,
        }
    }
}

#[derive(Debug, Serialize)]
struct AlertList {
    alerts: Vec<Listed>,
}

async fn list(
    State(state): State<AppState>,
    Extension(reader): Extension<Reader>,
    params: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<AlertList>, ApiError> {
    let Query(params) = params.map_err(|rejection| ApiError::bad_request(rejection.body_text()))?;
    let (since, until) = window(
        params.since.as_deref(),
        params.until.as_deref(),
        OffsetDateTime::now_utc(),
    )?;
    let scope = reader.scope();
    if !scope.sees_anything() {
        return Ok(Json(AlertList { alerts: Vec::new() }));
    }
    let stored = state.store.alerts_between(since, until, scope).await?;
    let stored = super::at_most(stored, crate::store::MAX_ALERTS, "alerts")?;
    let ids: Vec<i64> = stored.iter().map(|alert| alert.id).collect();
    let mut findings = state.store.latest_findings(&ids).await?;
    let alerts = stored
        .into_iter()
        .map(|alert| {
            let finding = findings.remove(&alert.id).map(ShownFinding::from);
            Listed {
                finding,
                ..listed(alert)
            }
        })
        .collect();
    Ok(Json(AlertList { alerts }))
}

#[derive(Debug, Serialize)]
struct Ranked {
    alert: Listed,
    /// The window ranked: changes from `since` up to, not including, `until`.
    #[serde(with = "time::serde::rfc3339")]
    since: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    until: OffsetDateTime,
    causes: Vec<Cause>,
}

/// The change sets before an alert, ranked, from the changes the reader may
/// see. Ranked when asked, so late events count as soon as they arrive.
async fn causes(
    State(state): State<AppState>,
    Extension(reader): Extension<Reader>,
    id: Result<Path<i64>, PathRejection>,
) -> Result<Json<Ranked>, ApiError> {
    let Path(id) = id.map_err(|rejection| ApiError::bad_request(rejection.body_text()))?;
    let scope = reader.scope();
    // An alert the reader can't see answers as one that doesn't exist.
    let stored = state
        .store
        .alert(id)
        .await?
        .filter(|stored| visible(scope, &stored.alert))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no alert with that id"))?;
    let (since, until) = state.ranking.window(&stored.alert);
    let causes = state
        .ranking
        .rank_stored(&state.store, &stored.alert, scope, &state.services)
        .await?;
    let finding = state
        .store
        .findings(id)
        .await?
        .into_iter()
        .next()
        .map(ShownFinding::from);
    Ok(Json(Ranked {
        alert: Listed {
            finding,
            ..listed(stored)
        },
        since,
        until,
        causes,
    }))
}

/// An alert the reader can see, or 404 as if it didn't exist.
async fn visible_alert(
    state: &AppState,
    reader: &Reader,
    id: i64,
) -> Result<StoredAlert, ApiError> {
    state
        .store
        .alert(id)
        .await?
        .filter(|stored| visible(reader.scope(), &stored.alert))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no alert with that id"))
}

#[derive(Debug, Serialize)]
struct FindingList {
    findings: Vec<ShownFinding>,
}

/// Every finding recorded about an alert, latest first.
async fn findings(
    State(state): State<AppState>,
    Extension(reader): Extension<Reader>,
    id: Result<Path<i64>, PathRejection>,
) -> Result<Json<FindingList>, ApiError> {
    let Path(id) = id.map_err(|rejection| ApiError::bad_request(rejection.body_text()))?;
    visible_alert(&state, &reader, id).await?;
    let findings = state.store.findings(id).await?;
    Ok(Json(FindingList {
        findings: findings.into_iter().map(ShownFinding::from).collect(),
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewFinding {
    cause_change: Option<String>,
    cause: Option<String>,
    resolution: Option<String>,
}

/// Records what caused an alert and how it was resolved, as the reader.
/// Earlier findings stay, so the history of what was thought is kept.
async fn record_finding(
    State(state): State<AppState>,
    Extension(reader): Extension<Reader>,
    headers: HeaderMap,
    id: Result<Path<i64>, PathRejection>,
    body: Result<Json<NewFinding>, JsonRejection>,
) -> Result<(StatusCode, Json<ShownFinding>), ApiError> {
    let Path(id) = id.map_err(|rejection| ApiError::bad_request(rejection.body_text()))?;
    let Json(body) = body.map_err(|rejection| ApiError::bad_request(rejection.body_text()))?;
    // A session rides along with any request the browser makes, so a post
    // must come from Tidemark's own pages. An agent's token doesn't.
    let session = matches!(reader, Reader::User { agent: false, .. });
    if session
        && !state
            .oidc
            .as_deref()
            .is_some_and(|oidc| oidc.posted_from_here(&headers))
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "a finding must be recorded from Tidemark's own pages",
        ));
    }
    if !reader.may_record() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "this agent may not record findings; the teams file allows it with record: true",
        ));
    }
    visible_alert(&state, &reader, id).await?;
    let text = |field: Option<String>, name: &str| -> Result<Option<String>, ApiError> {
        let field = field
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty());
        if field
            .as_ref()
            .is_some_and(|text| text.chars().count() > MAX_FINDING_CHARS)
        {
            return Err(ApiError::bad_request(format!(
                "{name} is longer than {MAX_FINDING_CHARS} characters"
            )));
        }
        Ok(field)
    };
    let cause = text(body.cause, "cause")?;
    let resolution = text(body.resolution, "resolution")?;
    let cause_change = match body.cause_change.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(change) => {
            // Only a change the reader can see can be named as the cause.
            let ulid = Ulid::from_str(change)
                .map_err(|_| ApiError::bad_request(format!("{change} is not a valid change id")))?;
            state
                .store
                .change(ulid)
                .await?
                .filter(|found| reader.scope().allows(found))
                .ok_or_else(|| ApiError::bad_request(format!("no change with id {ulid}")))?;
            Some(ulid.to_string())
        }
    };
    if cause_change.is_none() && cause.is_none() && resolution.is_none() {
        return Err(ApiError::bad_request(
            "give the change that caused it, the cause in words, or how it was resolved",
        ));
    }
    let finding = Finding {
        cause_change,
        cause,
        resolution,
        recorded_by: reader.name().to_owned(),
        recorded_at: OffsetDateTime::now_utc(),
    };
    state.store.record_finding(id, &finding).await?;
    Ok((StatusCode::CREATED, Json(finding.into())))
}

pub(super) fn listed(StoredAlert { id, alert }: StoredAlert) -> Listed {
    Listed {
        id,
        source: alert.source,
        name: alert.name,
        summary: alert.summary,
        severity: alert.severity,
        cluster: alert.cluster,
        namespace: alert.namespace,
        service: alert.service,
        aws_account: alert.aws_account,
        url: alert.url,
        started_at: alert.started_at,
        ended_at: alert.ended_at,
        finding: None,
    }
}

/// Whether the reader's teams cover an alert, by its cluster and namespace
/// or its AWS account. An alert with neither is for those who see all.
pub(super) fn visible(scope: &Scope, alert: &Alert) -> bool {
    match (&alert.cluster, &alert.namespace, &alert.aws_account) {
        _ if matches!(scope, Scope::All) => true,
        (Some(cluster), Some(namespace), _) => scope.sees_namespace(cluster, namespace),
        (Some(cluster), None, _) => scope.sees_whole_cluster(cluster),
        (None, _, Some(account)) => scope.sees_aws_account(account),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, sync::Arc};

    use axum::{
        body::Body,
        http::{Request, StatusCode, header},
    };
    use serde_json::{Value, json};

    use super::*;
    use crate::{
        api::testing::send,
        auth::tests::{offline, session_cookie},
        store::tests::memory_store,
        teams::Teams,
    };

    async fn state() -> AppState {
        let mut state = AppState::new(memory_store().await, Some("dev".into()));
        state.alert_token = Some("alerts".into());
        state
    }

    fn incoming(status: &str, labels: &Value) -> Value {
        json!({
            "status": status,
            "labels": labels,
            "annotations": {"summary": "Orders is failing its health check"},
            "startsAt": "2026-12-30T10:00:00Z",
            "endsAt": if status == "resolved" { "2026-12-30T10:20:00Z" } else { "0001-01-01T00:00:00Z" },
            "generatorURL": "http://prometheus:9090/graph?g0.expr=up",
            "fingerprint": "c0ffee",
        })
    }

    fn post(token: Option<&str>, body: &Value) -> Request<Body> {
        let mut request =
            Request::post("/v1/alerts").header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        request.body(Body::from(body.to_string())).unwrap()
    }

    async fn listed(state: AppState, cookie: Option<String>) -> Vec<Value> {
        let mut request =
            Request::get("/v1/alerts?since=2026-12-30T00:00:00Z&until=2026-12-31T00:00:00Z");
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        let (status, body) = send(state, request.body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["alerts"].as_array().unwrap().clone()
    }

    #[tokio::test]
    async fn a_window_longer_than_a_month_is_refused() {
        for (query, error) in [
            (
                "since=100000d",
                "a window is at most 31 days; ask for a shorter one",
            ),
            (
                "since=32d",
                "a window is at most 31 days; ask for a shorter one",
            ),
            (
                "since=2026-12-31T00:00:00Z&until=2026-12-30T00:00:00Z",
                "until must not be before since",
            ),
        ] {
            let request = get(&format!("/v1/alerts?{query}"), None);
            let (status, body) = send(state().await, request).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
            assert_eq!(body["error"], error, "{query}");
        }
        let (status, _) = send(state().await, get("/v1/alerts?since=31d", None)).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_scraped_alert_is_about_its_workload_not_the_exporter() {
        // Prometheus Operator labels every scraped series with the target's
        // endpoint and service, so on these `service` names an exporter.
        let state = state().await;
        let scraped = |name: &str, extra: Value| {
            let mut labels = json!({"alertname": name, "cluster": "contabo",
                "severity": "warning", "endpoint": "http",
                "service": "kube-prometheus-stack-kube-state-metrics",
                "job": "kube-state-metrics", "container": "kube-state-metrics",
                "pod": "kube-prometheus-stack-kube-state-metrics-6b8d9c7f5-x2x4q"});
            for (key, value) in extra.as_object().unwrap() {
                labels[key] = value.clone();
            }
            let mut alert = incoming("firing", &labels);
            alert["fingerprint"] = json!(name);
            alert
        };
        // CPUThrottlingHigh sums without endpoint but keeps the kubelet's
        // service; it names a pod's container, so `service` is still the
        // target that reported it.
        let mut throttled = incoming(
            "firing",
            &json!({"alertname": "CPUThrottlingHigh",
            "cluster": "contabo", "severity": "info", "namespace": "craverite",
            "service": "kube-prometheus-stack-kubelet", "instance": "37.60.234.56:10250",
            "pod": "craverite-787545b57f-tsbrs", "container": "cron"}),
        );
        throttled["fingerprint"] = json!("CPUThrottlingHigh");
        let alerts = json!({"status": "firing", "alerts": [
            scraped("KubeDeploymentReplicasMismatch",
                json!({"namespace": "craverite", "deployment": "craverite"})),
            scraped("KubeJobFailed",
                json!({"namespace": "databases", "job_name": "pg-dump-29979450"})),
            scraped("NodeRebootRequired", json!({"namespace": "monitoring",
                "service": "kube-prometheus-stack-prometheus-node-exporter"})),
            // A rule that sums by service keeps no endpoint, and there
            // `service` is the metric's own label.
            incoming("firing", &json!({"alertname": "HighErrorRate", "service": "checkout"})),
            throttled,
        ]});
        let (status, body) = send(state.clone(), post(Some("alerts"), &alerts)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let services: BTreeMap<String, Value> = listed(state, None)
            .await
            .into_iter()
            .map(|a| (a["name"].as_str().unwrap().to_owned(), a["service"].clone()))
            .collect();
        assert_eq!(
            services,
            BTreeMap::from([
                ("CPUThrottlingHigh".to_owned(), Value::Null),
                ("HighErrorRate".to_owned(), json!("checkout")),
                (
                    "KubeDeploymentReplicasMismatch".to_owned(),
                    json!("craverite")
                ),
                // No label names a workload the agent watches: no service.
                ("KubeJobFailed".to_owned(), Value::Null),
                ("NodeRebootRequired".to_owned(), Value::Null),
            ])
        );
    }

    #[tokio::test]
    async fn alertmanager_fires_then_resolves_one_alert() {
        let state = state().await;
        let labels = json!({"alertname": "OrdersDown", "severity": "critical",
            "cluster": "prod", "namespace": "shop", "app_kubernetes_io_name": "orders"});
        let firing = json!({"version": "4", "status": "firing",
            "alerts": [incoming("firing", &labels)]});
        let (status, body) = send(state.clone(), post(Some("alerts"), &firing)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["stored"], 1);
        send(state.clone(), post(Some("alerts"), &firing)).await;

        let alerts = listed(state.clone(), None).await;
        assert_eq!(alerts.len(), 1, "a repeat is stored once");
        assert_eq!(alerts[0]["source"], "alertmanager");
        assert_eq!(alerts[0]["name"], "OrdersDown");
        assert_eq!(alerts[0]["service"], "orders");
        assert_eq!(alerts[0]["severity"], "critical");
        assert!(
            alerts[0].get("ended_at").is_none(),
            "a zero endsAt is still firing"
        );
        assert!(alerts[0].get("fingerprint").is_none());

        let resolved = json!({"status": "resolved", "alerts": [incoming("resolved", &labels)]});
        send(state.clone(), post(Some("alerts"), &resolved)).await;
        let alerts = listed(state, None).await;
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0]["ended_at"], "2026-12-30T10:20:00Z");
    }

    #[tokio::test]
    async fn grafana_is_told_apart_and_text_is_masked() {
        let state = state().await;
        let mut alert = incoming(
            "firing",
            &json!({"alertname": "Latency", "service": "glpat-abcdefghijklmnopqrst"}),
        );
        alert["annotations"] = json!({"description": "token glpat-abcdefghijklmnopqrst leaked"});
        alert["generatorURL"] = json!("javascript:alert(1)");
        let notification = json!({"orgId": 1, "title": "[FIRING:1]", "alerts": [alert]});
        let (status, body) = send(state.clone(), post(Some("alerts"), &notification)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let alerts = listed(state, None).await;
        assert_eq!(alerts[0]["source"], "grafana");
        let text = alerts[0].to_string();
        assert!(!text.contains("glpat-abcdefghij"), "{text}");
        assert!(
            alerts[0].get("url").is_none(),
            "only web addresses are linked"
        );
    }

    #[tokio::test]
    async fn the_alert_token_is_required_and_bad_alerts_are_refused() {
        let body = json!({"alerts": [incoming("firing", &json!({"alertname": "A"}))]});
        let off = AppState::new(memory_store().await, Some("dev".into()));
        assert_eq!(
            send(off, post(Some("dev"), &body)).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        let state = state().await;
        assert_eq!(
            send(state.clone(), post(None, &body)).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(state.clone(), post(Some("dev"), &body)).await.0,
            StatusCode::UNAUTHORIZED,
            "the ingest token is not the alert token"
        );
        let empty = json!({"alerts": []});
        assert_eq!(
            send(state.clone(), post(Some("alerts"), &empty)).await.0,
            StatusCode::BAD_REQUEST
        );
        let mut odd = incoming("pending", &json!({}));
        let (status, _) = send(
            state.clone(),
            post(Some("alerts"), &json!({"alerts": [odd.clone()]})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        odd["status"] = json!("firing");
        odd["fingerprint"] = json!("");
        let (status, _) = send(
            state.clone(),
            post(Some("alerts"), &json!({"alerts": [odd]})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn alerts_follow_the_readers_teams() {
        let mut state = state().await;
        let teams: Teams = serde_norway::from_str(
            "teams:\n  - {name: payments, groups: [payments-eng], clusters: {prod: [payments]}, aws_accounts: ['111122223333']}\n",
        )
        .unwrap();
        state.oidc = Some(Arc::new(offline(teams, "https://tm.example.com/")));
        let cases = [
            ("Mine", json!({"cluster": "prod", "namespace": "payments"})),
            (
                "OtherNamespace",
                json!({"cluster": "prod", "namespace": "search"}),
            ),
            ("WholeCluster", json!({"cluster": "prod"})),
            ("MyAccount", json!({"aws_account": "111122223333"})),
            ("OtherAccount", json!({"aws_account": "999999999999"})),
            ("Nowhere", json!({})),
        ];
        let alerts: Vec<Value> = cases
            .iter()
            .enumerate()
            .map(|(i, (name, labels))| {
                let mut labels = labels.clone();
                labels["alertname"] = json!(name);
                let mut alert = incoming("firing", &labels);
                alert["fingerprint"] = json!(format!("f{i}"));
                alert
            })
            .collect();
        send(
            state.clone(),
            post(Some("alerts"), &json!({"alerts": alerts})),
        )
        .await;
        let cookie = session_cookie(&state, "ana@example.com", &["payments-eng"]).await;
        let seen: Vec<String> = listed(state, Some(cookie))
            .await
            .iter()
            .map(|a| a["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(seen, ["Mine", "MyAccount"]);
    }

    fn get(path: &str, cookie: Option<&str>) -> Request<Body> {
        let mut request = Request::get(path);
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        request.body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn the_demo_alerts_causes_put_the_security_group_edit_first() {
        let mut state = state().await;
        let now = OffsetDateTime::now_utc();
        crate::demo::load_changes(&state.store, &state.redactor, now)
            .await
            .unwrap();
        let mut replay = crate::demo::replay(now).unwrap();
        crate::demo::record_alert(&state.store, &mut replay)
            .await
            .unwrap();
        state.services = Arc::new(crate::demo::services(&replay));
        let id = replay.alerts[0].id.unwrap();

        let (status, body) = send(state, get(&format!("/v1/alerts/{id}/causes"), None)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["alert"]["name"], "Checkout is failing");
        let first = &body["causes"][0];
        assert!(
            first["changes"][0]["summary"]
                .as_str()
                .unwrap()
                .starts_with("RevokeSecurityGroupIngress"),
            "{body}"
        );
        assert_eq!(first["late"], true);
        assert_eq!(first["reasons"][0]["rule"], "depends_on");
        assert_eq!(first["reasons"][0]["text"], "checkout depends on orders-db");
        assert!(first["score"].as_i64().unwrap() > body["causes"][1]["score"].as_i64().unwrap());
    }

    #[tokio::test]
    async fn causes_follow_the_readers_teams() {
        let mut state = state().await;
        let teams: Teams = serde_norway::from_str(
            "teams:\n  - {name: payments, groups: [payments-eng], clusters: {prod: [payments]}}\n",
        )
        .unwrap();
        state.oidc = Some(Arc::new(offline(teams, "https://tm.example.com/")));
        let change = |namespace: &str, raw_ref: &str| {
            let mut change =
                crate::store::tests::incoming(tidemark_core::Source::Kubernetes, raw_ref, None);
            change.target.cluster = Some("prod".into());
            change.target.namespace = Some(namespace.into());
            change.occurred_at = OffsetDateTime::parse(
                "2026-12-30T09:50:00Z",
                &time::format_description::well_known::Rfc3339,
            )
            .unwrap();
            change
        };
        state
            .store
            .ingest(
                vec![change("payments", "mine"), change("search", "theirs")],
                OffsetDateTime::now_utc(),
            )
            .await
            .unwrap();
        let mine = incoming(
            "firing",
            &json!({"alertname": "Mine", "cluster": "prod", "namespace": "payments"}),
        );
        let mut other = incoming(
            "firing",
            &json!({"alertname": "Other", "cluster": "prod", "namespace": "search"}),
        );
        other["fingerprint"] = json!("other");
        let alerts = json!({"alerts": [mine, other]});
        send(state.clone(), post(Some("alerts"), &alerts)).await;
        let cookie = session_cookie(&state, "ana@example.com", &["payments-eng"]).await;
        let day = |hour: &str| {
            OffsetDateTime::parse(
                &format!("2026-12-30T{hour}:00:00Z"),
                &time::format_description::well_known::Rfc3339,
            )
            .unwrap()
        };
        let ids: Vec<i64> = state
            .store
            .alerts_between(day("00"), day("23"), &crate::teams::Scope::All)
            .await
            .unwrap()
            .iter()
            .map(|stored| stored.id)
            .collect();

        let (status, body) = send(
            state.clone(),
            get(&format!("/v1/alerts/{}/causes", ids[0]), Some(&cookie)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let namespaces: Vec<&str> = body["causes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["changes"][0]["target"]["namespace"].as_str().unwrap())
            .collect();
        assert_eq!(namespaces, ["payments"], "{body}");

        let (status, _) = send(
            state.clone(),
            get(&format!("/v1/alerts/{}/causes", ids[1]), Some(&cookie)),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "another team's alert is hidden"
        );
        let (status, _) = send(state.clone(), get("/v1/alerts/999/causes", Some(&cookie))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = send(state, get("/v1/alerts/x/causes", Some(&cookie))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// A server with sign-in whose payments team sees the payments
    /// namespace, two agents, a change in payments and one in search, and
    /// an alert in each namespace. Returns the alert ids and change ids, in
    /// that order.
    async fn with_findings() -> (AppState, [i64; 2], [String; 2]) {
        let mut state = state().await;
        let teams: Teams = serde_norway::from_str(&format!(
            "teams:\n  - {{name: payments, groups: [payments-eng], clusters: {{prod: [payments]}}}}\n\
             agents:\n  - {{name: reader, token_sha256: {}, teams: [payments]}}\n\
             \x20 - {{name: writer, token_sha256: {}, teams: [payments], record: true}}\n",
            crate::auth::token_hash("reader-token"),
            crate::auth::token_hash("writer-token"),
        ))
        .unwrap();
        state.oidc = Some(Arc::new(offline(teams, "https://tm.example.com/")));
        let change = |namespace: &str, raw_ref: &str| {
            let mut change =
                crate::store::tests::incoming(tidemark_core::Source::Kubernetes, raw_ref, None);
            change.target.cluster = Some("prod".into());
            change.target.namespace = Some(namespace.into());
            change
        };
        state
            .store
            .ingest(
                vec![change("payments", "mine"), change("search", "theirs")],
                OffsetDateTime::now_utc(),
            )
            .await
            .unwrap();
        let mine = incoming(
            "firing",
            &json!({"alertname": "Mine", "cluster": "prod", "namespace": "payments"}),
        );
        let mut other = incoming(
            "firing",
            &json!({"alertname": "Other", "cluster": "prod", "namespace": "search"}),
        );
        other["fingerprint"] = json!("other");
        send(
            state.clone(),
            post(Some("alerts"), &json!({"alerts": [mine, other]})),
        )
        .await;
        let all = |ids: Vec<(String, i64)>, first: &str| {
            ids.iter()
                .find(|(key, _)| key == first)
                .map(|(_, id)| *id)
                .unwrap()
        };
        let stored = state
            .store
            .alerts_between(
                OffsetDateTime::UNIX_EPOCH,
                OffsetDateTime::now_utc(),
                &Scope::All,
            )
            .await
            .unwrap();
        let ids: Vec<(String, i64)> = stored
            .iter()
            .map(|stored| (stored.alert.name.clone(), stored.id))
            .collect();
        let alerts = [all(ids.clone(), "Mine"), all(ids, "Other")];
        let changes = state
            .store
            .changes_between(
                OffsetDateTime::UNIX_EPOCH,
                OffsetDateTime::now_utc() + time::Duration::minutes(1),
                &Scope::All,
            )
            .await
            .unwrap();
        let change_id = |raw_ref: &str| {
            changes
                .iter()
                .find(|change| change.raw_ref == raw_ref)
                .map(|change| change.id.to_string())
                .unwrap()
        };
        (state, alerts, [change_id("mine"), change_id("theirs")])
    }

    fn record(id: i64, auth: (&str, &str), origin: Option<&str>, body: &Value) -> Request<Body> {
        let mut request = Request::post(format!("/v1/alerts/{id}/findings"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(auth.0, auth.1);
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        request.body(Body::from(body.to_string())).unwrap()
    }

    #[tokio::test]
    async fn people_record_what_caused_an_alert_and_the_latest_shows() {
        let (state, [alert, _], [mine, _]) = with_findings().await;
        let cookie = session_cookie(&state, "ana@example.com", &["payments-eng"]).await;
        let me = (header::COOKIE.as_str(), cookie.as_str());
        let here = Some("https://tm.example.com");

        let (status, body) = send(
            state.clone(),
            record(
                alert,
                me,
                here,
                &json!({"cause_change": mine, "resolution": "  Rolled back  "}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["recorded_by"], "ana@example.com");
        assert_eq!(body["resolution"], "Rolled back", "trimmed");
        let (status, body) = send(
            state.clone(),
            record(
                alert,
                me,
                here,
                &json!({"cause": "The pool size in a ConfigMap"}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");

        let (status, body) = send(
            state.clone(),
            get(&format!("/v1/alerts/{alert}/findings"), Some(&cookie)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let causes: Vec<&Value> = body["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| &f["cause"])
            .collect();
        assert_eq!(
            causes,
            [&json!("The pool size in a ConfigMap"), &Value::Null],
            "latest first"
        );

        let mine_listed = listed_since_epoch(state.clone(), &cookie).await;
        assert_eq!(
            mine_listed[0]["finding"]["cause"],
            "The pool size in a ConfigMap"
        );
        let (_, body) = send(
            state,
            get(&format!("/v1/alerts/{alert}/causes"), Some(&cookie)),
        )
        .await;
        assert_eq!(
            body["alert"]["finding"]["cause"],
            "The pool size in a ConfigMap"
        );
    }

    async fn listed_since_epoch(state: AppState, cookie: &str) -> Vec<Value> {
        let until = OffsetDateTime::now_utc() + time::Duration::minutes(1);
        let since = until - time::Duration::days(30);
        let format = &time::format_description::well_known::Rfc3339;
        let path = format!(
            "/v1/alerts?since={}&until={}",
            since.format(format).unwrap(),
            until.format(format).unwrap()
        );
        let (status, body) = send(state, get(&path, Some(cookie))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["alerts"].as_array().unwrap().clone()
    }

    #[tokio::test]
    async fn a_finding_comes_from_tidemarks_pages_and_says_something_the_reader_may_see() {
        let (state, [alert, theirs_alert], [_, theirs]) = with_findings().await;
        let cookie = session_cookie(&state, "ana@example.com", &["payments-eng"]).await;
        let me = (header::COOKIE.as_str(), cookie.as_str());
        let here = Some("https://tm.example.com");
        let said = json!({"resolution": "Rolled back"});
        for (request, status) in [
            (
                record(alert, me, Some("https://evil.example.com"), &said),
                StatusCode::FORBIDDEN,
            ),
            (
                record(alert, me, here, &json!({"cause": "   "})),
                StatusCode::BAD_REQUEST,
            ),
            (
                record(alert, me, here, &json!({"cause_change": theirs})),
                StatusCode::BAD_REQUEST,
            ),
            (
                record(alert, me, here, &json!({"cause_change": "nope"})),
                StatusCode::BAD_REQUEST,
            ),
            (
                record(
                    alert,
                    me,
                    here,
                    &json!({"cause": "x".repeat(MAX_FINDING_CHARS + 1)}),
                ),
                StatusCode::BAD_REQUEST,
            ),
            (
                record(alert, me, here, &json!({"owner": "me"})),
                StatusCode::BAD_REQUEST,
            ),
            (record(theirs_alert, me, here, &said), StatusCode::NOT_FOUND),
        ] {
            let (got, body) = send(state.clone(), request).await;
            assert_eq!(got, status, "{body}");
        }
        let (_, body) = send(
            state,
            get(&format!("/v1/alerts/{alert}/findings"), Some(&cookie)),
        )
        .await;
        assert_eq!(body["findings"], json!([]), "nothing was recorded");
    }

    #[tokio::test]
    async fn only_agents_the_teams_file_allows_record_findings() {
        let (state, [alert, _], _) = with_findings().await;
        let said = json!({"cause": "A security group change"});
        let bearer = |token: &str| format!("Bearer {token}");
        let reader = bearer("reader-token");
        let (status, body) = send(
            state.clone(),
            record(
                alert,
                (header::AUTHORIZATION.as_str(), &reader),
                None,
                &said,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let writer = bearer("writer-token");
        let (status, body) = send(
            state,
            record(
                alert,
                (header::AUTHORIZATION.as_str(), &writer),
                None,
                &said,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["recorded_by"], "agent:writer");
    }
}
