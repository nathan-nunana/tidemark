//! The built-in demo incident: a 30-minute checkout outage, the same one the
//! product mock replays. A new install has no history, so `--demo` loads it.

use anyhow::Context;
use serde::Deserialize;
use tidemark_core::{IncomingChange, Redactor};
use time::{Duration, OffsetDateTime, macros::datetime};

use crate::store::Store;

const FIXTURE: &str = include_str!("../demo/checkout-outage.json");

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

/// Redacts and stores the demo changes the way agent data is stored, each with
/// its own arrival time. Returns how many were new.
pub async fn load(
    store: &Store,
    redactor: &Redactor,
    now: OffsetDateTime,
) -> anyhow::Result<usize> {
    let demo: Vec<DemoChange> =
        serde_json::from_str(FIXTURE).context("the demo fixture is not valid")?;
    let shift = now - LENGTH - FIXTURE_START;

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
        load(&store, &Redactor::builtin(), NOW).await.unwrap();
        let changes = store
            .changes(&ChangeQuery {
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
            })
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
        assert_eq!(load(&store, &Redactor::builtin(), NOW).await.unwrap(), 0);
    }
}
