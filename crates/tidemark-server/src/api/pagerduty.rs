//! `POST /v1/alerts/pagerduty`: PagerDuty's V3 webhooks, on the intake
//! listener.
//!
//! PagerDuty signs each body with the subscription's secret. An incident
//! that triggers, resolves or reopens becomes an alert; every other event is
//! accepted and ignored, because PagerDuty turns a subscription off after
//! three refused deliveries in a row.
//!
//! A signed body can be captured and sent again. An event older than
//! PagerDuty's retry span is ignored, and a replay inside it changes nothing,
//! because an alert is kept once per incident and start and only ever gains
//! an end.

use std::fmt::Write as _;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use time::{Duration, OffsetDateTime};

use super::{
    ApiError,
    alerts::{MAX_NAME_BYTES, MAX_SUMMARY_CHARS, masked_text, web_address},
};
use crate::{app::AppState, store::Alert};

const SIGNATURE_HEADER: &str = "x-pagerduty-signature";
/// PagerDuty never sends more.
const MAX_BODY_BYTES: usize = 256 * 1024;
const MAX_ID_BYTES: usize = 64;
/// PagerDuty retries a delivery for up to 48 hours; the extra hour covers
/// clock skew and the last attempt.
const REPLAY_WINDOW: Duration = Duration::hours(49);

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/alerts/pagerduty", post(receive))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

#[derive(Debug, Deserialize)]
struct Webhook {
    event: Event,
}

#[derive(Debug, Deserialize)]
struct Event {
    #[serde(rename = "event_type")]
    kind: String,
    #[serde(with = "time::serde::rfc3339")]
    occurred_at: OffsetDateTime,
    data: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct Incident {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    reopened_at: Option<OffsetDateTime>,
    html_url: Option<String>,
    urgency: Option<String>,
    service: Option<ServiceRef>,
}

#[derive(Debug, Deserialize)]
struct ServiceRef {
    summary: Option<String>,
}

#[derive(Debug, Serialize)]
struct Recorded {
    stored: u64,
}

async fn receive(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<Recorded>), ApiError> {
    let Some(secret) = &state.pagerduty_secret else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "PagerDuty webhooks are off; start the server with --pagerduty-webhook-secret",
        ));
    };
    let signatures = headers
        .get(SIGNATURE_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if !signed(secret.as_bytes(), &body, signatures, "v1=") {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "missing or wrong X-PagerDuty-Signature",
        ));
    }
    let Webhook { event } = serde_json::from_slice(&body)
        .map_err(|err| ApiError::bad_request(format!("not a PagerDuty webhook: {err}")))?;
    // Accepted rather than refused: a refusal counts towards PagerDuty
    // turning the subscription off.
    if event.occurred_at < OffsetDateTime::now_utc() - REPLAY_WINDOW {
        tracing::warn!(occurred_at = %event.occurred_at, "ignored a PagerDuty event older than its retries");
        return Ok((StatusCode::ACCEPTED, Json(Recorded { stored: 0 })));
    }
    let Some(alert) = alert(&state, event)? else {
        return Ok((StatusCode::ACCEPTED, Json(Recorded { stored: 0 })));
    };
    let stored = state.store.record_alerts(&[alert]).await?;
    Ok((StatusCode::ACCEPTED, Json(Recorded { stored })))
}

/// Whether one of the `<prefix><hex>` signatures, comma-separated while a
/// secret rotates, is the body's HMAC-SHA256 under the secret. PagerDuty's
/// prefix is `v1=` and GitHub's `sha256=`.
pub(super) fn signed(secret: &[u8], body: &[u8], signatures: &str, prefix: &str) -> bool {
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret) else {
        return false;
    };
    mac.update(body);
    let expected = hex(&mac.finalize().into_bytes());
    signatures
        .split(',')
        .filter_map(|signature| signature.trim().strip_prefix(prefix))
        .any(|hex| {
            bool::from(
                hex.to_ascii_lowercase()
                    .as_bytes()
                    .ct_eq(expected.as_bytes()),
            )
        })
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// The alert an incident event makes, if it makes one. A reopened incident
/// starts a new alert, which a later resolve ends.
fn alert(state: &AppState, event: Event) -> Result<Option<Alert>, ApiError> {
    let resolved = match event.kind.as_str() {
        "incident.triggered" | "incident.reopened" => false,
        "incident.resolved" => true,
        _ => return Ok(None),
    };
    let incident: Incident = serde_json::from_value(event.data)
        .map_err(|err| ApiError::bad_request(format!("not an incident: {err}")))?;
    if incident.id.is_empty() || incident.id.len() > MAX_ID_BYTES {
        return Err(ApiError::bad_request(format!(
            "an incident id must be 1 to {MAX_ID_BYTES} bytes"
        )));
    }
    // A name PagerDuty gives that is blank or too long is left out.
    let name_of = |value: Option<String>| {
        value
            .filter(|value| !value.trim().is_empty() && value.len() <= MAX_NAME_BYTES)
            .map(|value| state.redactor.redact_identifier(&value).into_owned())
    };
    let opened = if event.kind == "incident.reopened" {
        incident.reopened_at.unwrap_or(event.occurred_at)
    } else {
        incident.reopened_at.unwrap_or(incident.created_at)
    };
    let started_at = opened.min(OffsetDateTime::now_utc());
    let title = if incident.title.trim().is_empty() {
        "Unnamed incident"
    } else {
        &incident.title
    };
    Ok(Some(Alert {
        source: "pagerduty".to_owned(),
        fingerprint: incident.id,
        name: masked_text(state, title, MAX_NAME_BYTES),
        summary: masked_text(state, title, MAX_SUMMARY_CHARS),
        severity: name_of(incident.urgency),
        service: name_of(incident.service.and_then(|service| service.summary)),
        // PagerDuty names no cluster, namespace or account.
        cluster: None,
        namespace: None,
        aws_account: None,
        url: web_address(state, incident.html_url),
        ended_at: resolved.then(|| event.occurred_at.max(started_at)),
        started_at,
    }))
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, http::Request};
    use serde_json::{Value, json};

    use super::*;
    use crate::{api::testing::send_intake as send, store::tests::memory_store};

    const SECRET: &str = "pd-secret";

    async fn state() -> AppState {
        let mut state = AppState::new(memory_store().await, Some("dev".into()));
        state.pagerduty_secret = Some(SECRET.into());
        state
    }

    fn sign(secret: &str, body: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body.as_bytes());
        format!("v1={}", hex(&mac.finalize().into_bytes()))
    }

    /// Three hours ago, on the hour: events must fall inside the replay window.
    fn base() -> OffsetDateTime {
        let now = OffsetDateTime::now_utc();
        now.replace_time(time::Time::from_hms(now.hour(), 0, 0).unwrap()) - Duration::hours(3)
    }

    /// `minutes` after [`base`], as PagerDuty writes times.
    fn at(minutes: i64) -> String {
        (base() + Duration::minutes(minutes))
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap()
    }

    fn event(kind: &str, at: &str, reopened_at: Option<&str>) -> Value {
        json!({"event": {
            "id": "01ABC",
            "event_type": kind,
            "resource_type": "incident",
            "occurred_at": at,
            "agent": null,
            "client": null,
            "data": {
                "id": "PGR0VU2",
                "type": "incident",
                "html_url": "https://acme.pagerduty.com/incidents/PGR0VU2",
                "number": 2,
                "status": "triggered",
                "created_at": self::at(0),
                "reopened_at": reopened_at,
                "title": "Orders is down",
                "service": {"id": "PF9KMXH", "summary": "orders", "type": "service_reference"},
                "urgency": "high",
            },
        }})
    }

    fn post(signature: Option<String>, body: &Value) -> Request<Body> {
        let mut request = Request::post("/v1/alerts/pagerduty");
        if let Some(signature) = signature {
            request = request.header(SIGNATURE_HEADER, signature);
        }
        request.body(Body::from(body.to_string())).unwrap()
    }

    fn signed_post(body: &Value) -> Request<Body> {
        post(Some(sign(SECRET, &body.to_string())), body)
    }

    async fn stored(state: &AppState) -> Vec<Alert> {
        state
            .store
            .alerts_between(
                base() - Duration::hours(1),
                base() + Duration::hours(4),
                &crate::teams::Scope::All,
            )
            .await
            .unwrap()
            .into_iter()
            .map(|stored| stored.alert)
            .collect()
    }

    #[tokio::test]
    async fn an_incident_triggers_resolves_and_reopens() {
        let state = state().await;
        let triggered = event("incident.triggered", &at(0), None);
        let (status, body) = send(state.clone(), signed_post(&triggered)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["stored"], 1);
        let resolved = event("incident.resolved", &at(30), None);
        send(state.clone(), signed_post(&resolved)).await;

        let alerts = stored(&state).await;
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].source, "pagerduty");
        assert_eq!(alerts[0].name, "Orders is down");
        assert_eq!(alerts[0].service.as_deref(), Some("orders"));
        assert_eq!(alerts[0].severity.as_deref(), Some("high"));
        assert_eq!(alerts[0].cluster, None);
        assert_eq!(alerts[0].ended_at, Some(base() + Duration::minutes(30)));

        let reopened = event("incident.reopened", &at(60), Some(&at(60)));
        send(state.clone(), signed_post(&reopened)).await;
        let again = event("incident.resolved", &at(75), Some(&at(60)));
        send(state.clone(), signed_post(&again)).await;
        let ends: Vec<_> = stored(&state)
            .await
            .iter()
            .map(|alert| (alert.started_at, alert.ended_at))
            .collect();
        let minutes = |m| base() + Duration::minutes(m);
        assert_eq!(
            ends,
            [
                (minutes(0), Some(minutes(30))),
                (minutes(60), Some(minutes(75)))
            ]
        );
    }

    #[tokio::test]
    async fn other_events_are_accepted_and_ignored() {
        let state = state().await;
        let acknowledged = event("incident.acknowledged", &at(5), None);
        let (status, body) = send(state.clone(), signed_post(&acknowledged)).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(body["stored"], 0);
        let service = json!({"event": {"event_type": "service.updated",
            "occurred_at": at(5), "data": {"id": "PF9KMXH"}}});
        let (status, _) = send(state.clone(), signed_post(&service)).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert!(stored(&state).await.is_empty());
    }

    #[tokio::test]
    async fn the_signature_is_checked() {
        let body = event("incident.triggered", &at(0), None);
        let off = AppState::new(memory_store().await, Some("dev".into()));
        assert_eq!(
            send(off, signed_post(&body)).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        let state = state().await;
        assert_eq!(
            send(state.clone(), post(None, &body)).await.0,
            StatusCode::UNAUTHORIZED
        );
        let forged = sign("other-secret", &body.to_string());
        assert_eq!(
            send(state.clone(), post(Some(forged.clone()), &body))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        let mut tampered = body.clone();
        tampered["event"]["data"]["title"] = json!("Something else");
        let signature = sign(SECRET, &body.to_string());
        assert_eq!(
            send(state.clone(), post(Some(signature.clone()), &tampered))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        // While a secret rotates, PagerDuty sends one signature per secret.
        let rotating = format!("{forged},{signature}");
        assert_eq!(
            send(state.clone(), post(Some(rotating), &body)).await.0,
            StatusCode::ACCEPTED
        );
    }

    #[tokio::test]
    async fn titles_and_links_are_masked() {
        let state = state().await;
        let mut body = event("incident.triggered", &at(0), None);
        body["event"]["data"]["title"] = json!("Leak of glpat-abcdefghijklmnopqrst");
        body["event"]["data"]["html_url"] = json!("javascript:alert(1)");
        let (status, _) = send(state.clone(), signed_post(&body)).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let alert = &stored(&state).await[0];
        assert!(
            !alert.summary.contains("glpat-abcdefghij"),
            "{}",
            alert.summary
        );
        assert!(!alert.name.contains("glpat-abcdefghij"), "{}", alert.name);
        assert_eq!(alert.url, None);
    }

    #[tokio::test]
    async fn an_event_older_than_pagerdutys_retries_is_ignored() {
        let state = state().await;
        let mut old = event("incident.triggered", &at(0), None);
        let two_days = (base() - Duration::hours(47))
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        old["event"]["occurred_at"] = json!(two_days);
        old["event"]["data"]["created_at"] = json!(two_days);
        // Accepted, so PagerDuty never counts it as a failed delivery.
        let (status, body) = send(state.clone(), signed_post(&old)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["stored"], 0);

        // Inside the window a replay is kept once, and cannot reopen an
        // alert that has ended.
        let triggered = event("incident.triggered", &at(0), None);
        let resolved = event("incident.resolved", &at(30), None);
        for body in [&triggered, &resolved, &triggered, &resolved, &triggered] {
            send(state.clone(), signed_post(body)).await;
        }
        let alerts = stored(&state).await;
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].ended_at, Some(base() + Duration::minutes(30)));
    }
}
