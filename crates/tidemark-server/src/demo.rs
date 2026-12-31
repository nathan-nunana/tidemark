//! The built-in demo incident: a 30-minute checkout outage, the same one the
//! product mock replays. A new install has no history, so `--demo` loads it.

use anyhow::Context;
use serde::{Deserialize, Serialize};
use tidemark_core::{IncomingChange, Redactor};
use time::{Duration, OffsetDateTime, macros::datetime};

use crate::{services::Services, store::Store};

const FIXTURE: &str = include_str!("../demo/checkout-outage.json");
const REPLAY_FIXTURE: &str = include_str!("../demo/checkout-outage-replay.json");

/// When the incident starts in the fixture. Loading shifts every time so the
/// incident ends at `now`, which keeps it inside the API's default window.
const FIXTURE_START: OffsetDateTime = datetime!(2026-12-30 02:00 UTC);
const LENGTH: Duration = Duration::minutes(30);
/// How long after a change it arrives, unless the fixture says otherwise.
const DEFAULT_DELAY: Duration = Duration::seconds(5);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DemoChange {
    change: IncomingChange,
    #[serde(default, with = "time::serde::rfc3339::option")]
    received_at: Option<OffsetDateTime>,
}

/// What the Replay screen draws besides changes: the service map, when each
/// service was unhealthy, and the alert. Nothing collects health yet, so only
/// the demo has one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Replay {
    #[serde(with = "time::serde::rfc3339")]
    pub start: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub end: OffsetDateTime,
    pub services: Vec<MapService>,
    /// Pairs of service ids the map draws a line between.
    pub links: Vec<[String; 2]>,
    pub health: Vec<HealthSpan>,
    pub alerts: Vec<Alert>,
}

/// A node on the service map. Changes land on it by target name when
/// `resource` is set, otherwise by service.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapService {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub column: u8,
    pub row: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// Status text while no health span covers the time.
    pub healthy: String,
}

/// A service was unhealthy from `from` up to, not including, `to`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthSpan {
    pub service: String,
    #[serde(with = "time::serde::rfc3339")]
    pub from: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub to: OffsetDateTime,
    pub status: HealthStatus,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Affected,
    Failing,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Alert {
    /// The stored alert's id, once [`record_alert`] has stored it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub service: String,
    pub title: String,
    #[serde(with = "time::serde::rfc3339")]
    pub fired_at: OffsetDateTime,
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub resolved_at: Option<OffsetDateTime>,
}

fn shift(now: OffsetDateTime) -> Duration {
    now - LENGTH - FIXTURE_START
}

/// The demo replay, shifted by the same amount as [`load_changes`] shifts the
/// changes when given the same `now`.
pub fn replay(now: OffsetDateTime) -> anyhow::Result<Replay> {
    let mut replay: Replay =
        serde_json::from_str(REPLAY_FIXTURE).context("the demo replay fixture is not valid")?;
    let shift = shift(now);
    replay.start += shift;
    replay.end += shift;
    for span in &mut replay.health {
        span.from += shift;
        span.to += shift;
    }
    for alert in &mut replay.alerts {
        alert.fired_at += shift;
        alert.resolved_at = alert.resolved_at.map(|at| at + shift);
    }
    Ok(replay)
}

/// The demo's alert as Tidemark stores alerts.
pub fn alert(replay: &Replay) -> Option<crate::store::Alert> {
    replay.alerts.first().map(|alert| crate::store::Alert {
        source: "demo".to_owned(),
        fingerprint: "checkout-outage".to_owned(),
        name: alert.title.clone(),
        summary: alert.title.clone(),
        severity: None,
        cluster: None,
        namespace: None,
        service: Some(alert.service.clone()),
        aws_account: None,
        url: None,
        started_at: alert.fired_at,
        ended_at: alert.resolved_at,
    })
}

/// Stores the demo's alert, so it can be ranked, and notes its id in the
/// replay.
pub async fn record_alert(store: &Store, replay: &mut Replay) -> anyhow::Result<()> {
    let Some(alert) = alert(replay) else {
        return Ok(());
    };
    store.record_alerts(std::slice::from_ref(&alert)).await?;
    let stored = store
        .alerts_between(
            alert.started_at,
            alert.started_at,
            &crate::teams::Scope::All,
        )
        .await?
        .into_iter()
        .find(|stored| stored.alert.fingerprint == alert.fingerprint)
        .context("the demo alert was not stored")?;
    replay.alerts[0].id = Some(stored.id);
    Ok(())
}

/// What each service in the demo depends on, from the links its map draws,
/// which run from what is depended on to what depends on it.
pub fn services(replay: &Replay) -> Services {
    Services::from_links(
        replay
            .links
            .iter()
            .map(|[upstream, downstream]| (downstream.as_str(), upstream.as_str())),
    )
}

/// Redacts and stores the demo changes the way agent data is stored, each with
/// its own arrival time. Returns how many were new.
pub async fn load_changes(
    store: &Store,
    redactor: &Redactor,
    now: OffsetDateTime,
) -> anyhow::Result<usize> {
    let demo: Vec<DemoChange> =
        serde_json::from_str(FIXTURE).context("the demo fixture is not valid")?;
    let shift = shift(now);

    let mut stored = 0;
    for DemoChange {
        mut change,
        received_at,
    } in demo
    {
        let received_at = received_at.unwrap_or(change.occurred_at + DEFAULT_DELAY) + shift;
        change.occurred_at += shift;
        redactor
            .redact(&mut change)
            .with_context(|| format!("demo change {} failed redaction", change.raw_ref))?;
        stored += store
            .ingest(vec![change], received_at)
            .await
            .context("could not store the demo incident")?
            .accepted;
    }
    Ok(stored)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use tidemark_core::ChangeEvent;

    use super::*;
    use crate::store::{ChangeQuery, tests::memory_store};

    const NOW: OffsetDateTime = datetime!(2027-01-05 14:00 UTC);

    async fn loaded() -> (Store, Vec<ChangeEvent>) {
        let store = memory_store().await;
        load_changes(&store, &Redactor::builtin(), NOW)
            .await
            .unwrap();
        let changes = store
            .changes(
                &ChangeQuery {
                    since: NOW - Duration::hours(2),
                    until: NOW,
                    source: None,
                    cluster: None,
                    namespace: None,
                    service: None,
                    aws_account: None,
                    resource: None,
                    actor: None,
                    limit: 1000,
                },
                &crate::teams::Scope::All,
            )
            .await
            .unwrap();
        (store, changes)
    }

    #[tokio::test]
    async fn demo_has_ten_events_in_six_change_sets() {
        let (_, changes) = loaded().await;
        assert_eq!(changes.len(), 10);
        let sets: HashSet<_> = changes.iter().map(|c| c.change_set_id).collect();
        assert_eq!(sets.len(), 6);
    }

    #[tokio::test]
    async fn demo_incident_ends_at_start() {
        let (_, changes) = loaded().await;
        let first = changes.iter().map(|c| c.occurred_at).min().unwrap();
        let last = changes.iter().map(|c| c.occurred_at).max().unwrap();
        assert_eq!(first, NOW - Duration::minutes(28));
        assert_eq!(last, NOW - Duration::minutes(6));
        assert!(changes.iter().all(|c| c.observed_at <= NOW));
    }

    #[tokio::test]
    async fn demo_keeps_late_arrival() {
        let (_, changes) = loaded().await;
        let revoke = changes
            .iter()
            .find(|c| c.action == "RevokeSecurityGroupIngress")
            .unwrap();
        assert_eq!(revoke.delay(), Duration::minutes(6));
    }

    #[tokio::test]
    async fn loading_twice_stores_nothing_new() {
        let (store, _) = loaded().await;
        assert_eq!(
            load_changes(&store, &Redactor::builtin(), NOW)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn replay_window_matches_demo_changes() {
        let (_, changes) = loaded().await;
        let replay = replay(NOW).unwrap();
        assert_eq!(replay.end, NOW);
        assert_eq!(replay.start, NOW - LENGTH);
        assert!(
            changes
                .iter()
                .all(|c| (replay.start..replay.end).contains(&c.occurred_at))
        );
        let revoke = changes
            .iter()
            .find(|c| c.action == "RevokeSecurityGroupIngress")
            .unwrap();
        let closed = replay
            .health
            .iter()
            .find(|s| s.service == "orders-db-sg")
            .unwrap();
        assert_eq!(closed.from, revoke.occurred_at);
    }

    #[test]
    fn replay_fixture_refers_only_to_known_services() {
        let replay = replay(NOW).unwrap();
        let ids: HashSet<_> = replay.services.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids.len(), replay.services.len(), "service ids are unique");
        let referenced = replay
            .links
            .iter()
            .flatten()
            .chain(replay.health.iter().map(|s| &s.service))
            .chain(replay.alerts.iter().map(|a| &a.service));
        for id in referenced {
            assert!(ids.contains(id.as_str()), "unknown service {id}");
        }
        for service in &replay.services {
            assert!(
                service.column <= 2 && service.row <= 3,
                "{} is off the map",
                service.id
            );
        }
    }

    #[test]
    fn health_spans_sit_inside_the_window() {
        let replay = replay(NOW).unwrap();
        for span in &replay.health {
            assert!(replay.start <= span.from && span.from < span.to && span.to <= replay.end);
        }
    }
}
