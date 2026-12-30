//! `GET /v1/changes` and `GET /v1/changes/{id}`.

use std::str::FromStr;

use axum::{
    Json, Router,
    extract::{Path, Query, Request, State, rejection::QueryRejection},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::Response,
    routing::get,
};
use serde::{Deserialize, Serialize};
use tidemark_core::{ChangeEvent, Source};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use ulid::Ulid;

use super::ApiError;
use crate::{app::AppState, store::ChangeQuery};

const DEFAULT_SINCE: &str = "2h";
const DEFAULT_LIMIT: u32 = 200;
const MAX_LIMIT: u32 = 1000;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/changes", get(list))
        .route("/v1/changes/{id}", get(one))
        .route_layer(middleware::from_fn(loopback_host_only))
}

/// Until reads are authenticated, refuse any Host other than a loopback name.
/// The server only binds to loopback, but a web page could still reach it
/// through DNS rebinding, and the browser would then send the page's host.
async fn loopback_host_only(request: Request, next: Next) -> Result<Response, ApiError> {
    let host = request
        .headers()
        .get(header::HOST)
        .map(|value| value.to_str().unwrap_or_default());
    if host.is_none_or(is_loopback_host) {
        Ok(next.run(request).await)
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "reads are only served to localhost until the read API has authentication",
        ))
    }
}

fn is_loopback_host(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => host.rsplit_once(':').map_or(host, |(name, _)| name),
    };
    name.eq_ignore_ascii_case("localhost")
        || name
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[derive(Debug, Deserialize)]
struct ListParams {
    since: Option<String>,
    until: Option<String>,
    source: Option<Source>,
    cluster: Option<String>,
    namespace: Option<String>,
    service: Option<String>,
    aws_account: Option<String>,
    resource: Option<String>,
    actor: Option<String>,
    limit: Option<u32>,
}

#[derive(Debug, Serialize)]
struct ChangeList {
    changes: Vec<ChangeEvent>,
}

async fn list(
    State(state): State<AppState>,
    params: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<ChangeList>, ApiError> {
    let Query(params) = params.map_err(|rejection| ApiError::bad_request(rejection.body_text()))?;
    let query = to_query(params, OffsetDateTime::now_utc())?;
    let changes = state.store.changes(&query).await?;
    Ok(Json(ChangeList { changes }))
}

async fn one(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ChangeEvent>, ApiError> {
    let ulid = Ulid::from_str(&id)
        .map_err(|_| ApiError::bad_request(format!("{id} is not a valid change id")))?;
    state
        .store
        .change(ulid)
        .await?
        .map(Json)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no change with id {ulid}")))
}

fn to_query(params: ListParams, now: OffsetDateTime) -> Result<ChangeQuery, ApiError> {
    let since =
        parse_since(params.since.as_deref().unwrap_or(DEFAULT_SINCE), now).ok_or_else(|| {
            ApiError::bad_request("since must be a duration such as 2h or an RFC 3339 time")
        })?;
    let until = match params.until.as_deref() {
        None => now,
        Some(until) => OffsetDateTime::parse(until, &Rfc3339)
            .map_err(|_| ApiError::bad_request("until must be an RFC 3339 time"))?,
    };
    let limit = params.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    Ok(ChangeQuery {
        since,
        until,
        source: params.source,
        cluster: params.cluster,
        namespace: params.namespace,
        service: params.service,
        aws_account: params.aws_account,
        resource: params.resource,
        actor: params.actor,
        limit,
    })
}

/// A duration back from `now`, such as `90s`, `30m`, `2h` or `7d`, or an
/// RFC 3339 time.
fn parse_since(since: &str, now: OffsetDateTime) -> Option<OffsetDateTime> {
    if let Some(ago) = parse_duration(since) {
        return now.checked_sub(ago);
    }
    OffsetDateTime::parse(since, &Rfc3339).ok()
}

fn parse_duration(text: &str) -> Option<time::Duration> {
    let split = text.len().checked_sub(1)?;
    let (amount, unit) = text.split_at(split);
    if amount.is_empty() || !amount.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let amount: i64 = amount.parse().ok()?;
    let seconds_per_unit = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => return None,
    };
    amount
        .checked_mul(seconds_per_unit)
        .map(time::Duration::seconds)
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use serde_json::Value;
    use tidemark_core::Source;
    use time::{Duration, OffsetDateTime};
    use ulid::Ulid;

    use crate::{
        api::testing::send,
        app::AppState,
        store::tests::{incoming, memory_store},
    };

    fn get(uri: &str) -> Request<Body> {
        Request::get(uri).body(Body::empty()).unwrap()
    }

    async fn seeded() -> AppState {
        let store = memory_store().await;
        let now = OffsetDateTime::now_utc();
        let mut checkout = incoming(Source::Kubernetes, "k8s:checkout", None);
        checkout.occurred_at = now - Duration::minutes(10);
        let mut payments = incoming(Source::Kubernetes, "k8s:payments", None);
        payments.occurred_at = now - Duration::minutes(5);
        payments.service = Some("payments".into());
        let fixed = incoming(Source::Gitlab, "gl:fixed", None);
        store
            .ingest(vec![checkout, payments, fixed], now)
            .await
            .unwrap();
        AppState::new(store, None)
    }

    fn refs(body: &Value) -> Vec<&str> {
        body["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["raw_ref"].as_str().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn lists_recent_changes_for_service() {
        let (status, body) =
            send(seeded().await, get("/v1/changes?service=checkout&since=1h")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(refs(&body), ["k8s:checkout"]);
    }

    #[tokio::test]
    async fn defaults_to_last_two_hours() {
        let (_, body) = send(seeded().await, get("/v1/changes")).await;
        assert_eq!(refs(&body), ["k8s:payments", "k8s:checkout"]);
    }

    #[tokio::test]
    async fn accepts_rfc3339_since() {
        let (status, body) = send(
            seeded().await,
            get("/v1/changes?since=2026-12-30T02:00:00Z&until=2026-12-30T03:00:00Z&source=gitlab"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(refs(&body), ["gl:fixed"]);
    }

    #[tokio::test]
    async fn rejects_bad_since_and_limit() {
        let (status, body) = send(seeded().await, get("/v1/changes?since=yesterday")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body["error"],
            "since must be a duration such as 2h or an RFC 3339 time"
        );

        for limit in ["0", "1001"] {
            let (status, body) =
                send(seeded().await, get(&format!("/v1/changes?limit={limit}"))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "limit={limit}");
            assert_eq!(body["error"], "limit must be between 1 and 1000");
        }

        let (status, body) = send(seeded().await, get("/v1/changes?source=jenkins")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("source"), "{body}");
    }

    #[tokio::test]
    async fn gets_one_change_or_404() {
        let state = seeded().await;
        let (_, list) = send(state.clone(), get("/v1/changes")).await;
        let id = list["changes"][0]["id"].as_str().unwrap().to_owned();

        let (status, body) = send(state.clone(), get(&format!("/v1/changes/{id}"))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["id"], id);

        let unknown = Ulid::nil();
        let (status, body) = send(state.clone(), get(&format!("/v1/changes/{unknown}"))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], format!("no change with id {unknown}"));

        let (status, body) = send(state, get("/v1/changes/not-a-ulid")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "not-a-ulid is not a valid change id");
    }

    #[tokio::test]
    async fn rejects_requests_for_non_loopback_hosts() {
        let state = seeded().await;
        for host in ["localhost:7800", "127.0.0.1:5173", "[::1]:7800"] {
            let request = Request::get("/v1/changes")
                .header("host", host)
                .body(Body::empty())
                .unwrap();
            let (status, _) = send(state.clone(), request).await;
            assert_eq!(status, StatusCode::OK, "{host}");
        }
        let request = Request::get("/v1/changes")
            .header("host", "evil.example:7800")
            .body(Body::empty())
            .unwrap();
        let (status, body) = send(state, request).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            body["error"],
            "reads are only served to localhost until the read API has authentication"
        );
    }

    #[test]
    fn parses_since_units_and_rejects_others() {
        let now = OffsetDateTime::now_utc();
        let cases = [
            ("90s", 90),
            ("30m", 30 * 60),
            ("2h", 2 * 3600),
            ("7d", 7 * 86_400),
        ];
        for (since, seconds) in cases {
            assert_eq!(
                super::parse_since(since, now),
                Some(now - Duration::seconds(seconds)),
                "{since}"
            );
        }
        for bad in ["2x", "h", "", "-1h", "1.5h", "99999999999999999999d"] {
            assert_eq!(super::parse_since(bad, now), None, "{bad}");
        }
    }
}
