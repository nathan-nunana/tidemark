//! The built-in demo: a 30-minute checkout outage, the same one the product
//! mock replays, and the two hours around it in a second cluster, all on
//! one replay of the last two hours, with
//! three more alerts, an agent outage and what people's agents asked. A new
//! install has no history, so `--demo` loads it.

use anyhow::Context;
use serde::{Deserialize, Serialize};
use tidemark_core::{IncomingChange, Redactor};
use time::{Duration, OffsetDateTime, macros::datetime};

use crate::{
    app::AppState,
    services::Services,
    store::{AgentRead, AgentReport, ChangeQuery, Read, Store},
};

const FIXTURE: &str = include_str!("../demo/checkout-outage.json");
const REPLAY_FIXTURE: &str = include_str!("../demo/checkout-outage-replay.json");
/// Changes in the two hours around the outage, most in `prod-us-1`.
const AROUND_FIXTURE: &str = include_str!("../demo/around-the-outage.json");
const ALERTS_FIXTURE: &str = include_str!("../demo/around-the-outage-alerts.json");

/// The demo's clusters, each watched by an agent.
const CLUSTERS: [&str; 2] = ["prod-eu-1", "prod-us-1"];
/// When `prod-us-1`'s agent was away, in the fixture's time.
const AGENT_AWAY: (OffsetDateTime, OffsetDateTime) = (
    datetime!(2026-12-30 01:35 UTC),
    datetime!(2026-12-30 01:47 UTC),
);
/// How often the demo's agents say they are running, well inside
/// [`crate::store::GAP_AFTER`].
const HEARTBEAT_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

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
    /// Each repository and a service its merges rolled out to.
    pub deploys: Vec<[String; 2]>,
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
    /// The app the node is part of. AWS resources leave it out and join the
    /// app of what depends on them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Where it lives: a workload's cluster, or an AWS resource's account and
    /// region. The map names its areas by them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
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
    /// The tool that sent it, such as `alertmanager`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DemoAlert {
    source: String,
    fingerprint: String,
    name: String,
    summary: String,
    severity: Option<String>,
    cluster: Option<String>,
    namespace: Option<String>,
    service: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    started_at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    ended_at: Option<OffsetDateTime>,
}

/// The demo's alert as Tidemark stores alerts.
pub fn alert(replay: &Replay) -> Option<crate::store::Alert> {
    replay.alerts.first().map(|alert| crate::store::Alert {
        source: alert.source.clone().unwrap_or_else(|| "demo".to_owned()),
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

/// Loads all of the demo into `state` as if it ended at `now`, and returns
/// how many changes were new. With `own_services`, the demo's map says what
/// depends on what.
pub async fn load(
    state: &mut AppState,
    own_services: bool,
    now: OffsetDateTime,
) -> anyhow::Result<usize> {
    let loaded = load_changes(&state.store, &state.redactor, now).await?;
    let mut replay = replay(now)?;
    record_alert(&state.store, &mut replay).await?;
    load_alerts(&state.store, now).await?;
    link_alerts(&state.store, &mut replay).await?;
    load_agents(&state.store, now).await?;
    if own_services {
        state.services = std::sync::Arc::new(services(&replay));
    }
    load_agent_calls(state, &replay).await?;
    state.demo = Some(std::sync::Arc::new(replay));
    Ok(loaded)
}

/// Redacts and stores the demo changes the way agent data is stored, each with
/// its own arrival time. Returns how many were new.
pub async fn load_changes(
    store: &Store,
    redactor: &Redactor,
    now: OffsetDateTime,
) -> anyhow::Result<usize> {
    let shift = shift(now);
    let mut stored = 0;
    for DemoChange {
        mut change,
        received_at,
    } in fixture_changes(FIXTURE)?
        .into_iter()
        .chain(fixture_changes(AROUND_FIXTURE)?)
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

fn fixture_changes(text: &str) -> anyhow::Result<Vec<DemoChange>> {
    serde_json::from_str(text).context("a demo fixture is not valid")
}

/// Notes the stored id of each alert the replay shows beyond the first, so
/// its causes can be ranked. They are stored from the alerts fixture.
async fn link_alerts(store: &Store, replay: &mut Replay) -> anyhow::Result<()> {
    let stored = store
        .alerts_between(replay.start, replay.end, &crate::teams::Scope::All)
        .await?;
    for alert in replay.alerts.iter_mut().filter(|a| a.id.is_none()) {
        let found = stored
            .iter()
            .find(|s| {
                s.alert.service.as_deref() == Some(alert.service.as_str())
                    // The store keeps less precision than the replay.
                    && (s.alert.started_at - alert.fired_at).abs() < Duration::seconds(1)
            })
            .with_context(|| format!("the demo alert on {} was not stored", alert.service))?;
        alert.id = Some(found.id);
    }
    Ok(())
}

/// Stores the alerts around the outage, from Alertmanager, Grafana and
/// PagerDuty, so they can be listed and ranked.
async fn load_alerts(store: &Store, now: OffsetDateTime) -> anyhow::Result<()> {
    let demo: Vec<DemoAlert> =
        serde_json::from_str(ALERTS_FIXTURE).context("the demo alerts fixture is not valid")?;
    let shift = shift(now);
    let alerts: Vec<_> = demo
        .into_iter()
        .map(|alert| crate::store::Alert {
            source: alert.source,
            fingerprint: alert.fingerprint,
            name: alert.name,
            summary: alert.summary,
            severity: alert.severity,
            cluster: alert.cluster,
            namespace: alert.namespace,
            service: alert.service,
            aws_account: None,
            url: None,
            started_at: alert.started_at + shift,
            ended_at: alert.ended_at.map(|at| at + shift),
        })
        .collect();
    store.record_alerts(&alerts).await?;
    Ok(())
}

fn report(cluster: &str) -> AgentReport {
    AgentReport {
        audit: Some(vec![
            if cluster == "prod-us-1" {
                "cloudwatch"
            } else {
                "webhook"
            }
            .to_owned(),
        ]),
        extra_permissions: Some(Vec::new()),
    }
}

/// Heartbeats from the demo's agents up to `now`, with the time
/// `prod-us-1`'s was away recorded as a gap.
async fn load_agents(store: &Store, now: OffsetDateTime) -> anyhow::Result<()> {
    let shift = shift(now);
    let (left, back) = AGENT_AWAY;
    store
        .heartbeat("prod-us-1", &report("prod-us-1"), left + shift)
        .await?;
    // Beats since it came back, each close enough to the last to leave no gap.
    let mut beat = back + shift;
    while beat < now {
        store
            .heartbeat("prod-us-1", &report("prod-us-1"), beat)
            .await?;
        beat += Duration::minutes(1);
    }
    for cluster in CLUSTERS {
        store.heartbeat(cluster, &report(cluster), now).await?;
    }
    Ok(())
}

/// Keeps the demo's agents beating while the server runs, so they don't
/// show as gone two minutes after it starts.
pub async fn keep_agents_running(store: Store) {
    let mut every = tokio::time::interval(HEARTBEAT_EVERY);
    every.tick().await;
    loop {
        every.tick().await;
        for cluster in CLUSTERS {
            if let Err(err) = store
                .heartbeat(cluster, &report(cluster), OffsetDateTime::now_utc())
                .await
            {
                tracing::warn!(error = format!("{err:#}"), cluster, "demo heartbeat failed");
            }
        }
    }
}

/// One read an agent made through `tm mcp`, minutes after the outage began.
struct AgentStep {
    at: OffsetDateTime,
    reader: &'static str,
    tool: &'static str,
    call: &'static str,
    path: String,
}

/// What two people's agents asked during the outages, each answered by the
/// API as it answers now and recorded at the time it was asked.
async fn load_agent_calls(state: &AppState, replay: &Replay) -> anyhow::Result<()> {
    let shift = shift(replay.end);
    let store = &state.store;
    let checkout = replay
        .alerts
        .first()
        .and_then(|alert| alert.id)
        .context("the demo alert was not stored")?;
    let recommendations = store
        .alerts_between(replay.start, replay.end, &crate::teams::Scope::All)
        .await?
        .into_iter()
        .find(|stored| stored.alert.name == "RecommendationsDown")
        .context("the demo alerts were not stored")?
        .id;
    let revoke = store
        .changes(
            &ChangeQuery {
                since: replay.start,
                until: replay.end,
                source: None,
                cluster: None,
                namespace: None,
                service: None,
                aws_account: None,
                resource: Some("orders-db-sg".to_owned()),
                actor: None,
                limit: 10,
            },
            &crate::teams::Scope::All,
        )
        .await?
        .into_iter()
        .find(|change| change.action == "RevokeSecurityGroupIngress")
        .context("the demo security group change was not stored")?
        .id;

    let steps = agent_steps(shift, checkout, recommendations, revoke);
    for step in steps {
        let (status, answer) = answer(state, &step.path).await?;
        let read = Read {
            at: step.at,
            reader: step.reader.to_owned(),
            subject: None,
            path: step.path,
            status,
        };
        let agent = AgentRead {
            tool: Some(step.tool.to_owned()),
            call: Some(step.call.to_owned()),
            answer_bytes: answer.len(),
            answer: (answer.len() <= crate::auth::ANSWER_LIMIT)
                .then(|| String::from_utf8(answer).ok())
                .flatten(),
        };
        store.record_read(&read, Some(&agent)).await?;
    }
    Ok(())
}

/// Ana asks about the checkout outage, then Sam about recommendations.
fn agent_steps(
    shift: Duration,
    checkout: i64,
    recommendations: i64,
    revoke: ulid::Ulid,
) -> [AgentStep; 6] {
    let at = |time: OffsetDateTime| time + shift;
    [
        AgentStep {
            at: at(datetime!(2026-12-30 02:18:10 UTC)),
            reader: "ana@example.com",
            tool: "changes_before_alert",
            call: "demo-call-1",
            path: "/v1/alerts?since=24h".to_owned(),
        },
        AgentStep {
            at: at(datetime!(2026-12-30 02:18:11 UTC)),
            reader: "ana@example.com",
            tool: "changes_before_alert",
            call: "demo-call-1",
            path: format!("/v1/alerts/{checkout}/causes"),
        },
        AgentStep {
            at: at(datetime!(2026-12-30 02:19:02 UTC)),
            reader: "ana@example.com",
            tool: "get_change",
            call: "demo-call-2",
            path: format!("/v1/changes/{revoke}"),
        },
        AgentStep {
            at: at(datetime!(2026-12-30 02:19:40 UTC)),
            reader: "ana@example.com",
            tool: "who_changed",
            call: "demo-call-3",
            path: "/v1/changes?resource=orders-db-sg&since=24h&limit=200".to_owned(),
        },
        AgentStep {
            at: at(datetime!(2026-12-30 02:19:55 UTC)),
            reader: "sam@example.com",
            tool: "changes_before_alert",
            call: "demo-call-4",
            path: "/v1/alerts?since=24h".to_owned(),
        },
        AgentStep {
            at: at(datetime!(2026-12-30 02:19:56 UTC)),
            reader: "sam@example.com",
            tool: "changes_before_alert",
            call: "demo-call-4",
            path: format!("/v1/alerts/{recommendations}/causes"),
        },
    ]
}

/// The read API's answer to `path`, as a local reader gets it.
async fn answer(state: &AppState, path: &str) -> anyhow::Result<(u16, Vec<u8>)> {
    use tower::ServiceExt;
    let request = axum::http::Request::get(path)
        .header(axum::http::header::HOST, "localhost")
        .body(axum::body::Body::empty())?;
    let response = crate::app::router(state.clone())
        .oneshot(request)
        .await
        .context("the demo could not ask its own API")?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .context("the demo could not read its own API's answer")?;
    anyhow::ensure!(
        status.is_success(),
        "the demo's read of {path} answered {status}"
    );
    Ok((status.as_u16(), bytes.to_vec()))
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
    async fn demo_has_every_source_and_both_clusters() {
        let (_, changes) = loaded().await;
        assert_eq!(changes.len(), 27);
        let sets: HashSet<_> = changes.iter().map(|c| c.change_set_id).collect();
        assert_eq!(sets.len(), 17);
        let sources: HashSet<_> = changes.iter().map(|c| c.source).collect();
        assert_eq!(sources.len(), 8, "{sources:?}");
        let clusters: HashSet<_> = changes
            .iter()
            .filter_map(|c| c.target.cluster.as_deref())
            .collect();
        assert_eq!(clusters, HashSet::from(CLUSTERS));
    }

    #[tokio::test]
    async fn demo_ends_at_start() {
        let (_, changes) = loaded().await;
        let first = changes.iter().map(|c| c.occurred_at).min().unwrap();
        let last = changes.iter().map(|c| c.occurred_at).max().unwrap();
        assert_eq!(first, NOW - Duration::minutes(112));
        assert_eq!(last, NOW - Duration::minutes(6));
        assert!(changes.iter().all(|c| c.observed_at <= NOW));
    }

    #[tokio::test]
    async fn demo_keeps_late_arrival_and_masks_a_leaked_webhook() {
        let (_, changes) = loaded().await;
        let revoke = changes
            .iter()
            .find(|c| c.action == "RevokeSecurityGroupIngress")
            .unwrap();
        assert_eq!(revoke.delay(), Duration::minutes(6));
        assert!(changes.iter().any(|c| c.found_late));
        let push = changes.iter().find(|c| c.action == "push").unwrap();
        assert!(
            push.summary
                .ends_with("https://hooks.slack.com/services/[redacted]"),
            "{}",
            push.summary
        );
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
        assert_eq!(replay.start, NOW - Duration::hours(2));
        let outage: HashSet<_> = fixture_changes(FIXTURE)
            .unwrap()
            .into_iter()
            .map(|c| c.change.raw_ref)
            .collect();
        let outage: Vec<_> = changes
            .iter()
            .filter(|c| outage.contains(&c.raw_ref))
            .collect();
        assert_eq!(outage.len(), 10);
        assert!(
            outage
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
            .chain(&replay.deploys)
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

    /// Every alert's top cause, by alert name, as the server ranks them.
    async fn top_causes(state: &AppState) -> Vec<(String, String)> {
        let alerts = state
            .store
            .alerts_between(NOW - Duration::hours(2), NOW, &crate::teams::Scope::All)
            .await
            .unwrap();
        let mut top = Vec::new();
        for stored in alerts {
            let causes = state
                .ranking
                .rank_stored(
                    &state.store,
                    &stored.alert,
                    &crate::teams::Scope::All,
                    &state.services,
                )
                .await
                .unwrap();
            top.push((stored.alert.name, causes[0].changes[0].summary.clone()));
        }
        top.sort();
        top
    }

    #[tokio::test]
    async fn every_alert_on_the_replay_is_stored_and_in_its_window() {
        let mut state = AppState::new(memory_store().await, None);
        // A real clock has fractions of a second, which the store rounds.
        load(&mut state, true, NOW + Duration::nanoseconds(123_456_789))
            .await
            .unwrap();
        let replay = state.demo.as_ref().unwrap();
        assert_eq!(replay.alerts.len(), 4);
        let sources: HashSet<_> = replay
            .alerts
            .iter()
            .filter_map(|a| a.source.as_deref())
            .collect();
        assert_eq!(
            sources,
            HashSet::from(["alertmanager", "grafana", "pagerduty"])
        );
        for alert in &replay.alerts {
            assert!(alert.id.is_some(), "{} has no stored id", alert.title);
            assert!((replay.start..replay.end).contains(&alert.fired_at));
        }
    }

    #[tokio::test]
    async fn the_whole_demo_loads_with_a_cause_for_every_alert() {
        let mut state = AppState::new(memory_store().await, None);
        assert_eq!(load(&mut state, true, NOW).await.unwrap(), 27);

        let top = top_causes(&state).await;
        let top: Vec<_> = top.iter().map(|(a, c)| (a.as_str(), c.as_str())).collect();
        assert_eq!(
            top,
            [
                (
                    "Checkout is failing",
                    "RevokeSecurityGroupIngress on orders-db-sg, tcp 5432 from cluster-nodes"
                ),
                (
                    "Ingress5xxRate",
                    "Upgraded ingress-nginx to revision 7 (ingress-nginx-4.11.3)"
                ),
                (
                    "RecommendationsDown",
                    "Upgrade of recommendations to revision 13 (recommendations-3.5.0) failed"
                ),
                (
                    "Search latency above 800 ms",
                    "Merged #311 into main: Boost exact matches in search ranking"
                ),
            ]
        );

        let gaps = state
            .store
            .gaps(NOW - Duration::hours(2), NOW, NOW)
            .await
            .unwrap();
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert_eq!(gaps[0].cluster, "prod-us-1");
        assert_eq!(gaps[0].to.unwrap() - gaps[0].from, Duration::minutes(12));

        let reads = state
            .store
            .agent_reads(NOW - Duration::hours(1), NOW, 100)
            .await
            .unwrap();
        assert_eq!(reads.len(), 6);
        for (read, agent) in &reads {
            assert_eq!(read.status, 200, "{}", read.path);
            assert!(read.at < NOW && read.at > NOW - LENGTH);
            assert!(agent.answer.is_some(), "{}", read.path);
        }
    }
}
