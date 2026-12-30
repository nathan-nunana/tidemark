//! Change storage on SQLite. The SQL avoids SQLite-only features so the
//! same queries can run on Postgres later.

use std::str::FromStr;

use serde::Serialize;
use sqlx::{
    Sqlite, SqlitePool, Transaction,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use tidemark_core::{ChangeEvent, IncomingChange};
use time::OffsetDateTime;
use ulid::Ulid;

const MAX_SUMMARY_BYTES: usize = 4096;

#[derive(Debug, Clone)]
pub struct Store {
    pool: SqlitePool,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct IngestOutcome {
    pub accepted: usize,
    pub duplicates: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    /// The batch was rejected as a whole; nothing was stored.
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

impl Store {
    pub async fn connect(url: &str) -> anyhow::Result<Self> {
        let options = SqliteConnectOptions::from_str(url)?;
        // Each connection to an in-memory database is a new empty database,
        // so keep exactly one open for the life of the pool.
        let pool = if url == "sqlite::memory:" {
            SqlitePoolOptions::new()
                .max_connections(1)
                .idle_timeout(None)
                .max_lifetime(None)
                .connect_with(options)
                .await?
        } else {
            SqlitePoolOptions::new().connect_with(options).await?
        };
        sqlx::migrate!().run(&pool).await?;
        Ok(Self { pool })
    }

    /// Stores a batch in one transaction. A change already stored under the
    /// same source and `raw_ref` is counted as a duplicate, so agents can
    /// safely resend after a failure.
    pub async fn ingest(
        &self,
        changes: Vec<IncomingChange>,
        observed_at: OffsetDateTime,
    ) -> Result<IngestOutcome, IngestError> {
        for (index, change) in changes.iter().enumerate() {
            validate(index + 1, change)?;
        }

        let mut tx = self.pool.begin().await?;
        let mut outcome = IngestOutcome::default();
        for change in changes {
            let source = wire_name(&change.source);
            let exists: Option<i64> =
                sqlx::query_scalar("SELECT 1 FROM change_events WHERE source = ? AND raw_ref = ?")
                    .bind(&source)
                    .bind(&change.raw_ref)
                    .fetch_optional(&mut *tx)
                    .await?;
            if exists.is_some() {
                outcome.duplicates += 1;
                continue;
            }

            let change_set_id = match &change.revision {
                Some(revision) => existing_change_set(&mut tx, revision).await?,
                None => None,
            }
            .unwrap_or_else(Ulid::generate);
            let event = ChangeEvent::from_incoming(change, Ulid::generate(), observed_at, change_set_id);
            insert(&mut tx, &event).await?;
            outcome.accepted += 1;
        }
        tx.commit().await?;
        Ok(outcome)
    }
}

fn validate(position: usize, change: &IncomingChange) -> Result<(), IngestError> {
    if change.summary.len() > MAX_SUMMARY_BYTES {
        return Err(IngestError::Invalid(format!(
            "change {position}: summary is longer than {MAX_SUMMARY_BYTES} bytes"
        )));
    }
    Ok(())
}

async fn existing_change_set(
    tx: &mut Transaction<'_, Sqlite>,
    revision: &str,
) -> Result<Option<Ulid>, IngestError> {
    let id: Option<String> =
        sqlx::query_scalar("SELECT change_set_id FROM change_events WHERE revision = ? LIMIT 1")
            .bind(revision)
            .fetch_optional(&mut **tx)
            .await?;
    id.map(|id| Ulid::from_str(&id).map_err(|e| sqlx::Error::Decode(Box::new(e))))
        .transpose()
        .map_err(IngestError::from)
}

async fn insert(tx: &mut Transaction<'_, Sqlite>, event: &ChangeEvent) -> Result<(), sqlx::Error> {
    let target = &event.target;
    sqlx::query(
        "INSERT INTO change_events (id, occurred_at, observed_at, source, kind, action, actor, \
         cluster, namespace, resource_type, name, aws_account, region, arn, service, summary, \
         diff, risk, links, raw_ref, revision, change_set_id) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(event.id.to_string())
    .bind(unix_millis(event.occurred_at))
    .bind(unix_millis(event.observed_at))
    .bind(wire_name(&event.source))
    .bind(wire_name(&event.kind))
    .bind(&event.action)
    .bind(&event.actor)
    .bind(&target.cluster)
    .bind(&target.namespace)
    .bind(&target.resource_type)
    .bind(&target.name)
    .bind(&target.aws_account)
    .bind(&target.region)
    .bind(&target.arn)
    .bind(&event.service)
    .bind(&event.summary)
    .bind(event.diff.as_ref().map(serde_json::Value::to_string))
    .bind(i64::from(event.risk.get()))
    .bind(
        (!event.links.is_empty())
            .then(|| serde_json::to_string(&event.links).ok())
            .flatten(),
    )
    .bind(&event.raw_ref)
    .bind(&event.revision)
    .bind(event.change_set_id.to_string())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The serde name of a unit enum variant, such as `cloudtrail`.
fn wire_name<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        _ => unreachable!("only unit enum variants are stored by wire name"),
    }
}

fn unix_millis(t: OffsetDateTime) -> i64 {
    // Incoming times are limited to years 0000 to 9999, well inside i64.
    i64::try_from(t.unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX)
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::json;
    use tidemark_core::{IncomingChange, Source};
    use time::macros::datetime;

    use super::*;

    pub(crate) fn incoming(
        source: Source,
        raw_ref: &str,
        revision: Option<&str>,
    ) -> IncomingChange {
        serde_json::from_value(json!({
            "occurred_at": "2026-12-30T02:14:07Z",
            "source": source,
            "kind": "deploy",
            "action": "update",
            "actor": "unknown",
            "target": {"cluster": "prod-eu-1", "namespace": "shop"},
            "service": "checkout",
            "summary": "image web:1.42 → web:1.43",
            "risk": 40,
            "raw_ref": raw_ref,
            "revision": revision,
        }))
        .unwrap()
    }

    pub(crate) async fn memory_store() -> Store {
        Store::connect("sqlite::memory:").await.unwrap()
    }

    async fn change_set_ids(store: &Store) -> Vec<(String, String)> {
        sqlx::query_as("SELECT raw_ref, change_set_id FROM change_events ORDER BY raw_ref")
            .fetch_all(&store.pool)
            .await
            .unwrap()
    }

    const NOW: OffsetDateTime = datetime!(2026-12-30 02:20:00 UTC);

    #[tokio::test]
    async fn ingest_is_idempotent_on_source_and_raw_ref() {
        let store = memory_store().await;
        let change = incoming(Source::Kubernetes, "k8s:1", None);

        let first = store.ingest(vec![change.clone()], NOW).await.unwrap();
        let second = store.ingest(vec![change], NOW).await.unwrap();

        assert_eq!(
            first,
            IngestOutcome {
                accepted: 1,
                duplicates: 0
            }
        );
        assert_eq!(
            second,
            IngestOutcome {
                accepted: 0,
                duplicates: 1
            }
        );
    }

    #[tokio::test]
    async fn same_raw_ref_from_another_source_is_not_a_duplicate() {
        let store = memory_store().await;
        let outcome = store
            .ingest(
                vec![
                    incoming(Source::Kubernetes, "ref-1", None),
                    incoming(Source::Gitlab, "ref-1", None),
                ],
                NOW,
            )
            .await
            .unwrap();
        assert_eq!(
            outcome,
            IngestOutcome {
                accepted: 2,
                duplicates: 0
            }
        );
    }

    #[tokio::test]
    async fn same_revision_shares_change_set() {
        let store = memory_store().await;
        store
            .ingest(
                vec![
                    incoming(Source::Gitlab, "gl:merge", Some("a1b2c3")),
                    incoming(Source::Kubernetes, "k8s:rollout", Some("a1b2c3")),
                    incoming(Source::Kubernetes, "k8s:scale", None),
                ],
                NOW,
            )
            .await
            .unwrap();

        let ids = change_set_ids(&store).await;
        assert_eq!(ids[0].0, "gl:merge");
        assert_eq!(ids[1].0, "k8s:rollout");
        assert_eq!(ids[2].0, "k8s:scale");
        assert_eq!(ids[0].1, ids[1].1);
        assert_ne!(ids[0].1, ids[2].1);
    }

    #[tokio::test]
    async fn late_event_joins_existing_change_set() {
        let store = memory_store().await;
        store
            .ingest(
                vec![incoming(Source::Kubernetes, "k8s:rollout", Some("a1b2c3"))],
                NOW,
            )
            .await
            .unwrap();

        let mut late = incoming(Source::Gitlab, "gl:merge", Some("a1b2c3"));
        late.occurred_at = datetime!(2026-12-30 02:05:00 UTC);
        store
            .ingest(vec![late], NOW + time::Duration::minutes(10))
            .await
            .unwrap();

        let ids = change_set_ids(&store).await;
        assert_eq!(ids[0].1, ids[1].1);
    }

    #[tokio::test]
    async fn failed_batch_stores_nothing() {
        let store = memory_store().await;
        let mut too_long = incoming(Source::Kubernetes, "k8s:2", None);
        too_long.summary = "x".repeat(4097);

        let err = store
            .ingest(
                vec![incoming(Source::Kubernetes, "k8s:1", None), too_long],
                NOW,
            )
            .await
            .unwrap_err();

        assert!(
            matches!(&err, IngestError::Invalid(msg)
            if msg == "change 2: summary is longer than 4096 bytes"),
            "{err}"
        );
        assert!(change_set_ids(&store).await.is_empty());
    }
}
