//! Change storage on SQLite or Postgres, chosen by the database URL. Every
//! statement is one text for both: `$1` placeholders, which SQLite also
//! reads, plain types, and numbers bound as `i64`. Each database has its own
//! migrations, because their column types differ.

use std::{collections::HashMap, str::FromStr};

use anyhow::Context;
use serde::Serialize;
use serde::de::DeserializeOwned;
use sqlx::{
    Any, AnyPool, Arguments, Encode, Executor, Row, Transaction, Type,
    any::{AnyArguments, AnyPoolOptions, AnyRow},
};
use tidemark_core::{ChangeEvent, IncomingChange, Kind, Risk, Source, Target};
use time::{Duration, OffsetDateTime};
use ulid::Ulid;

use crate::{
    retention::Cutoffs,
    teams::{Grants, Scope},
};

const MAX_SUMMARY_BYTES: usize = 4096;
const MAX_REVISIONS: usize = 8;
/// Longest `raw_ref`, service or revision. They're indexed, and Postgres
/// refuses an index entry over about 2.7 KB.
const MAX_KEY_BYTES: usize = 1024;
/// Longest action, actor or target field; longer ones are cut.
const MAX_NAME_BYTES: usize = 1024;
/// Most clusters heartbeats may create. The shared `--ingest-token` can name
/// any cluster, so without a limit one taken token could fill the Sources
/// list and the gap checks with made-up clusters.
pub const MAX_CLUSTERS: i64 = 1000;

/// A heartbeat named a new cluster when there were already [`MAX_CLUSTERS`].
#[derive(Debug, thiserror::Error)]
#[error("Tidemark already has {MAX_CLUSTERS} clusters, so a heartbeat can't add another")]
pub struct TooManyClusters;

/// How stale a session's stored last use may get before a read updates it,
/// so a busy user's reads don't each write.
const LAST_USED_STEP: Duration = Duration::minutes(1);
/// Most links a change keeps, and the longest one. Longer links are
/// dropped, since a cut URL leads somewhere else.
const MAX_LINKS: usize = 16;
const MAX_LINK_BYTES: usize = 2048;
/// Largest diff kept, as JSON. A larger one says only that it was too large,
/// as the agent does for Helm values.
const MAX_DIFF_BYTES: usize = 256 * 1024;

/// An agent that hasn't sent a heartbeat for this long counts as offline, so
/// changes in that time may be missing. Agents send one every 30 seconds.
pub const GAP_AFTER: time::Duration = time::Duration::minutes(2);

/// A time when an agent wasn't heard from. `to` is `None` while it still
/// isn't.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Gap {
    pub cluster: String,
    #[serde(with = "time::serde::rfc3339")]
    pub from: OffsetDateTime,
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub to: Option<OffsetDateTime>,
}

#[derive(Debug, Clone)]
pub struct Store {
    pool: AnyPool,
    postgres: bool,
}

/// A statement built piece by piece, with `$1` placeholders for both
/// databases. sqlx's `QueryBuilder` writes `?` for `Any`, which Postgres
/// doesn't read.
struct Sql {
    text: String,
    args: AnyArguments,
    count: usize,
}

impl Sql {
    fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            args: AnyArguments::default(),
            count: 0,
        }
    }

    fn push(&mut self, text: &str) -> &mut Self {
        self.text.push_str(text);
        self
    }

    fn bind<T>(&mut self, value: T) -> &mut Self
    where
        T: for<'q> Encode<'q, Any> + Type<Any> + Send + 'static,
    {
        self.count += 1;
        self.text.push('$');
        self.text.push_str(&self.count.to_string());
        self.args
            .add(value)
            .expect("binding a plain value to Any can't fail");
        self
    }

    /// `(a, b, c)` for an `IN`.
    fn bind_list<T>(&mut self, values: impl IntoIterator<Item = T>) -> &mut Self
    where
        T: for<'q> Encode<'q, Any> + Type<Any> + Send + 'static,
    {
        self.push("(");
        for (index, value) in values.into_iter().enumerate() {
            if index > 0 {
                self.push(", ");
            }
            self.bind(value);
        }
        self.push(")")
    }

    fn query(self) -> sqlx::query::Query<'static, Any, AnyArguments> {
        // The text is fixed fragments and column names from this file;
        // every value is bound.
        sqlx::query_with(sqlx::AssertSqlSafe(self.text), self.args)
    }
}

/// A search over stored changes. `since` is inclusive and `until` exclusive;
/// every other filter is an exact match when set.
#[derive(Debug, Clone)]
pub struct ChangeQuery {
    pub since: OffsetDateTime,
    pub until: OffsetDateTime,
    pub source: Option<Source>,
    pub cluster: Option<String>,
    pub namespace: Option<String>,
    pub service: Option<String>,
    pub aws_account: Option<String>,
    /// Matches the target's name or its ARN.
    pub resource: Option<String>,
    pub actor: Option<String>,
    pub limit: u32,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct IngestOutcome {
    pub accepted: usize,
    pub duplicates: usize,
}

/// The newest change Tidemark heard of from one source, cluster and account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceActivity {
    pub source: Source,
    pub cluster: Option<String>,
    pub aws_account: Option<String>,
    pub last_event: OffsetDateTime,
}

/// A cluster's agent, as of its last heartbeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub cluster: String,
    pub last_seen: OffsetDateTime,
    pub report: AgentReport,
}

/// What an agent says about itself in each heartbeat.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentReport {
    /// Its audit log readers, or `None` when it didn't say.
    pub audit: Option<Vec<String>>,
    /// What it may do beyond reading what it watches, such as
    /// `patch deployments.apps`, or `None` when it didn't say.
    pub extra_permissions: Option<Vec<String>>,
}

/// A workload's health from `at` until the next report for the same
/// workload. `status` is `healthy`, `affected`, `failing` or `gone`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthReport {
    pub cluster: String,
    pub namespace: String,
    pub workload_kind: String,
    pub workload: String,
    pub service: String,
    /// The app the workload is part of, when its labels say.
    pub project: Option<String>,
    pub status: String,
    pub text: String,
    pub at: OffsetDateTime,
}

/// An alert as stored, with the id that names it in the API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAlert {
    pub id: i64,
    pub alert: Alert,
}

/// One check of what a notification channel was told about an alert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// 0, 1 or 2: the check at 0, 5 or 15 minutes after the alert started.
    pub stage: i64,
    /// The top change set IDs, best first.
    pub causes: Vec<String>,
    /// Whether anything was sent.
    pub posted: bool,
}

/// What someone recorded about an alert afterwards. At least one of the
/// cause, the change that caused it, and the resolution is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The id of the change event that caused the alert.
    pub cause_change: Option<String>,
    /// The cause in words, for one that no recorded change explains.
    pub cause: Option<String>,
    /// What was done to resolve it.
    pub resolution: Option<String>,
    /// The person or `agent:<name>` who recorded it.
    pub recorded_by: String,
    pub recorded_at: OffsetDateTime,
}

/// A fixed query for alerts: the columns [`stored_alert`] reads, then `$rest`.
/// The most alerts one read returns. A read fetches one more, so its caller
/// can tell the window held more and ask for a shorter one.
pub const MAX_ALERTS: usize = 5_000;
/// The most health reports one read returns, the same way.
pub const MAX_HEALTH_REPORTS: usize = 20_000;

macro_rules! select_alerts {
    ($rest:literal) => {
        concat!(
            "SELECT id, source, fingerprint, name, summary, severity, cluster, namespace, \
             service, aws_account, url, started_at, ended_at FROM alerts ",
            $rest
        )
    };
}

fn finding(row: &AnyRow) -> anyhow::Result<Finding> {
    Ok(Finding {
        cause_change: row.try_get("cause_change")?,
        cause: row.try_get("cause")?,
        resolution: row.try_get("resolution")?,
        recorded_by: row.try_get("recorded_by")?,
        recorded_at: from_unix_millis(row.try_get("recorded_at")?)?,
    })
}

fn stored_alert(row: &AnyRow) -> anyhow::Result<StoredAlert> {
    Ok(StoredAlert {
        id: row.try_get("id")?,
        alert: Alert {
            source: row.try_get("source")?,
            fingerprint: row.try_get("fingerprint")?,
            name: row.try_get("name")?,
            summary: row.try_get("summary")?,
            severity: row.try_get("severity")?,
            cluster: row.try_get("cluster")?,
            namespace: row.try_get("namespace")?,
            service: row.try_get("service")?,
            aws_account: row.try_get("aws_account")?,
            url: row.try_get("url")?,
            started_at: from_unix_millis(row.try_get("started_at")?)?,
            ended_at: row
                .try_get::<Option<i64>, _>("ended_at")?
                .map(from_unix_millis)
                .transpose()?,
        },
    })
}

/// An alert monitoring sent, from when it started until it resolved.
/// `source` is `alertmanager`, `grafana`, `pagerduty` or `demo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub source: String,
    pub fingerprint: String,
    pub name: String,
    pub summary: String,
    pub severity: Option<String>,
    pub cluster: Option<String>,
    pub namespace: Option<String>,
    pub service: Option<String>,
    pub aws_account: Option<String>,
    pub url: Option<String>,
    pub started_at: OffsetDateTime,
    pub ended_at: Option<OffsetDateTime>,
}

/// A signed-in user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// The identity provider's stable id for the user.
    pub subject: String,
    /// What the audit log and the UI call the user: an email address when
    /// the provider gives one.
    pub name: String,
    pub groups: Vec<String>,
}

/// One signed-in request, as the read audit log keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Read {
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub reader: String,
    /// The person's OIDC subject, which their provider assigns and they
    /// can't change. `reader` is a name they may be able to choose. Agents
    /// have none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub path: String,
    pub status: u16,
}

/// What the audit log keeps about an agent's read, besides the read itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRead {
    /// The MCP tool the read served, as `tm` names it.
    pub tool: Option<String>,
    /// Groups the reads that one tool call made.
    pub call: Option<String>,
    /// The JSON answer, when it was small enough to keep.
    pub answer: Option<String>,
    pub answer_bytes: usize,
}

/// Who made a change, read from an audit log after the change was sent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attribution {
    pub raw_ref: String,
    pub actor: String,
    /// Set for a scale, whose audit event can't show that it wrote: the
    /// actor applies only to a change that set replicas to exactly this.
    #[serde(default)]
    pub replicas: Option<i64>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct AttributeOutcome {
    /// Stored changes that now name their actor.
    pub attributed: usize,
    /// Held until their change arrives.
    pub pending: usize,
    /// Their change already names an actor, which is left as it is, or
    /// isn't the replica change a scale asked for.
    pub unchanged: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    /// The batch was rejected as a whole; nothing was stored.
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Database(sqlx::Error),
}

impl From<sqlx::Error> for IngestError {
    fn from(err: sqlx::Error) -> Self {
        match err.as_database_error() {
            Some(db) if unstorable(&err) => {
                Self::Invalid(format!("a value can't be stored: {}", db.message()))
            }
            _ => Self::Database(err),
        }
    }
}

/// Whether the database refused a value rather than failed: Postgres refuses
/// text SQLite takes, such as a NUL character (22021), bytes it can't convert
/// (22P05) or an index entry that is too long (54000). Callers refuse the
/// item, so a sender splits its batch and drops it instead of resending it
/// forever.
pub fn unstorable(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .is_some_and(|code| matches!(&*code, "22021" | "22P05" | "54000"))
}

impl Store {
    /// Connects to `sqlite:` or `postgres:` URL and brings its schema up to
    /// date.
    pub async fn connect(url: &str) -> anyhow::Result<Self> {
        sqlx::any::install_default_drivers();
        let postgres = url.starts_with("postgres:") || url.starts_with("postgresql:");
        anyhow::ensure!(
            postgres || url.starts_with("sqlite:"),
            "the database URL must start with sqlite: or postgres:"
        );
        let pool = if url == "sqlite::memory:" {
            // Each connection to an in-memory database is a new empty
            // database, so keep exactly one open for the life of the pool.
            AnyPoolOptions::new()
                .max_connections(1)
                .idle_timeout(None)
                .max_lifetime(None)
                .connect(url)
                .await?
        } else if postgres {
            AnyPoolOptions::new().connect(url).await?
        } else {
            // WAL lets readers run while one ingest writes. sqlx's 5 second
            // busy timeout makes a second writer wait its turn.
            AnyPoolOptions::new()
                .after_connect(|conn, _| {
                    Box::pin(async move {
                        conn.execute("PRAGMA journal_mode = WAL").await?;
                        Ok(())
                    })
                })
                .connect(url)
                .await?
        };
        if postgres {
            sqlx::migrate!("./migrations/postgres").run(&pool).await?;
        } else {
            sqlx::migrate!("./migrations/sqlite").run(&pool).await?;
        }
        Ok(Self { pool, postgres })
    }

    /// A transaction that holds the write lock from its start, so two
    /// writers queue instead of both reading and then one failing. SQLite
    /// does this with `BEGIN IMMEDIATE`; on Postgres every writer that needs
    /// it takes the same advisory lock.
    async fn begin_write(&self) -> Result<Transaction<'static, Any>, sqlx::Error> {
        if self.postgres {
            let mut tx = self.pool.begin().await?;
            sqlx::query("SELECT pg_advisory_xact_lock(7428)")
                .execute(&mut *tx)
                .await?;
            Ok(tx)
        } else {
            self.pool.begin_with("BEGIN IMMEDIATE").await
        }
    }

    /// Stores a batch in one transaction. A change already stored under the
    /// same source and `raw_ref` is counted as a duplicate, so agents can
    /// safely resend after a failure.
    pub async fn ingest(
        &self,
        mut changes: Vec<IncomingChange>,
        observed_at: OffsetDateTime,
    ) -> Result<IngestOutcome, IngestError> {
        for (index, change) in changes.iter_mut().enumerate() {
            normalise(change);
            // A blank revision would join every change that carries one.
            change.revisions.retain(|r| !r.trim().is_empty());
            let mut seen = std::collections::HashSet::new();
            change.revisions.retain(|r| seen.insert(r.clone()));
            validate(index + 1, change)?;
        }

        let mut tx = self.begin_write().await?;
        let mut outcome = IngestOutcome::default();
        for change in changes {
            let change_set_id = if change.revisions.is_empty() {
                Ulid::generate()
            } else {
                change_set_for(&mut tx, &change.revisions).await?
            };
            let mut event =
                ChangeEvent::from_incoming(change, Ulid::generate(), observed_at, change_set_id);
            let pending = take_pending_actor(&mut tx, &event).await?;
            if let Some(actor) = pending {
                event.actor = actor;
            }
            if insert(&mut tx, &event).await? {
                outcome.accepted += 1;
            } else {
                outcome.duplicates += 1;
            }
        }
        tx.commit().await?;
        Ok(outcome)
    }

    /// Every change inside `scope` in the window, up to 5000, newest first,
    /// for ranking.
    pub async fn changes_between(
        &self,
        since: OffsetDateTime,
        until: OffsetDateTime,
        scope: &Scope,
    ) -> anyhow::Result<Vec<ChangeEvent>> {
        let query = ChangeQuery {
            since,
            until,
            source: None,
            cluster: None,
            namespace: None,
            service: None,
            aws_account: None,
            resource: None,
            actor: None,
            limit: 5000,
        };
        self.changes(&query, scope).await
    }

    /// Changes in the window, newest first by when they happened, not by
    /// when Tidemark heard about them.
    /// Only changes inside `scope` are returned.
    pub async fn changes(
        &self,
        q: &ChangeQuery,
        scope: &Scope,
    ) -> anyhow::Result<Vec<ChangeEvent>> {
        let mut sql = Sql::new("SELECT * FROM change_events WHERE occurred_at >= ");
        sql.bind(unix_millis(q.since));
        if let Scope::Limited(grants) = scope {
            sql.push(" AND ");
            push_grants(&mut sql, grants);
        }
        sql.push(" AND occurred_at < ");
        sql.bind(unix_millis(q.until));
        let filters = [
            ("source", q.source.as_ref().map(wire_name)),
            ("cluster", q.cluster.clone()),
            ("namespace", q.namespace.clone()),
            ("service", q.service.clone()),
            ("aws_account", q.aws_account.clone()),
            ("actor", q.actor.clone()),
        ];
        for (column, value) in filters {
            if let Some(value) = value {
                sql.push(&format!(" AND {column} = "));
                sql.bind(value);
            }
        }
        if let Some(resource) = &q.resource {
            sql.push(" AND (name = ");
            sql.bind(resource.clone());
            sql.push(" OR arn = ");
            sql.bind(resource.clone());
            sql.push(")");
        }
        sql.push(" ORDER BY occurred_at DESC, id DESC LIMIT ");
        sql.bind(i64::from(q.limit));

        sql.query()
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(row_to_event)
            .collect()
    }

    pub async fn change(&self, id: Ulid) -> anyhow::Result<Option<ChangeEvent>> {
        sqlx::query("SELECT * FROM change_events WHERE id = $1")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(row_to_event)
            .transpose()
    }

    /// Deletes changes that happened before their source's cutoff, and
    /// returns how many. Gaps and agents follow the Kubernetes cutoff, and the
    /// read audit log the default one; agents' answers in it go at the
    /// earliest source's cutoff.
    pub async fn delete_older_than(&self, cutoffs: &Cutoffs) -> anyhow::Result<u64> {
        let mut tx = self.pool.begin().await?;
        let mut deleted = 0;
        for (source, cutoff) in &cutoffs.by_source {
            deleted +=
                sqlx::query("DELETE FROM change_events WHERE source = $1 AND occurred_at < $2")
                    .bind(wire_name(source))
                    .bind(unix_millis(*cutoff))
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
        }
        let mut rest = Sql::new("DELETE FROM change_events WHERE occurred_at < ");
        rest.bind(unix_millis(cutoffs.default));
        if !cutoffs.by_source.is_empty() {
            rest.push(" AND source NOT IN ");
            rest.bind_list(
                cutoffs
                    .by_source
                    .iter()
                    .map(|(source, _)| wire_name(source)),
            );
        }
        deleted += rest.query().execute(&mut *tx).await?.rows_affected();

        // An alert goes when it ended before the cutoff, or started before it
        // and never said it resolved.
        sqlx::query("DELETE FROM alerts WHERE COALESCE(ended_at, started_at) < $1")
            .bind(unix_millis(cutoffs.default))
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM notifications WHERE alert_id NOT IN (SELECT id FROM alerts)")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM alert_findings WHERE alert_id NOT IN (SELECT id FROM alerts)")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM read_audit WHERE at < $1")
            .bind(unix_millis(cutoffs.default))
            .execute(&mut *tx)
            .await?;
        // An agent's answer can quote changes from any source, so it goes
        // with the source kept for the shortest time.
        let answers = cutoffs
            .by_source
            .iter()
            .map(|(_, cutoff)| *cutoff)
            .fold(cutoffs.default, OffsetDateTime::max);
        sqlx::query("UPDATE read_audit SET answer = NULL WHERE answer IS NOT NULL AND at < $1")
            .bind(unix_millis(answers))
            .execute(&mut *tx)
            .await?;
        let kubernetes = unix_millis(cutoffs.of(Source::Kubernetes));
        sqlx::query("DELETE FROM gaps WHERE ended_at < $1")
            .bind(kubernetes)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM agents WHERE last_seen < $1")
            .bind(kubernetes)
            .execute(&mut *tx)
            .await?;
        // Keep each workload's latest report, which says how it is now,
        // unless the workload is gone.
        sqlx::query(
            "DELETE FROM health WHERE at < $1 AND (status = 'gone' OR id <> \
             (SELECT latest.id FROM health latest \
              WHERE latest.cluster = health.cluster AND latest.namespace = health.namespace \
              AND latest.workload_kind = health.workload_kind \
              AND latest.workload = health.workload \
              ORDER BY latest.at DESC, latest.id DESC LIMIT 1))",
        )
        .bind(kubernetes)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(deleted)
    }

    /// Stores health reports, skipping any that repeat the workload's latest
    /// status and text. Returns how many were stored.
    pub async fn record_health(&self, reports: &[HealthReport]) -> anyhow::Result<usize> {
        let mut tx = self.begin_write().await?;
        let mut stored = 0;
        for report in reports {
            let mut report = report.clone();
            [
                &mut report.cluster,
                &mut report.namespace,
                &mut report.workload_kind,
                &mut report.workload,
                &mut report.service,
                &mut report.status,
                &mut report.text,
            ]
            .into_iter()
            .chain(&mut report.project)
            .for_each(without_nul);
            let latest: Option<(String, String)> = sqlx::query_as(
                "SELECT status, text FROM health \
                 WHERE cluster = $1 AND namespace = $2 AND workload_kind = $3 AND workload = $4 \
                 ORDER BY at DESC, id DESC LIMIT 1",
            )
            .bind(&report.cluster)
            .bind(&report.namespace)
            .bind(&report.workload_kind)
            .bind(&report.workload)
            .fetch_optional(&mut *tx)
            .await?;
            if latest.is_some_and(|(status, text)| status == report.status && text == report.text) {
                continue;
            }
            sqlx::query(
                "INSERT INTO health \
                 (cluster, namespace, workload_kind, workload, service, project, status, text, at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            )
            .bind(&report.cluster)
            .bind(&report.namespace)
            .bind(&report.workload_kind)
            .bind(&report.workload)
            .bind(&report.service)
            .bind(&report.project)
            .bind(&report.status)
            .bind(&report.text)
            .bind(unix_millis(report.at))
            .execute(&mut *tx)
            .await?;
            stored += 1;
        }
        tx.commit().await?;
        Ok(stored)
    }

    /// Stores alerts. A repeat of one already stored changes nothing,
    /// except that the first one to say it resolved sets when. A copy that
    /// starts later ends any open earlier copy when it starts. Returns how
    /// many were new or newly resolved.
    pub async fn record_alerts(&self, alerts: &[Alert]) -> anyhow::Result<u64> {
        let mut tx = self.begin_write().await?;
        let mut changed = 0;
        let sent_at = unix_millis(OffsetDateTime::now_utc());
        for alert in alerts {
            let mut alert = alert.clone();
            [
                &mut alert.source,
                &mut alert.fingerprint,
                &mut alert.name,
                &mut alert.summary,
            ]
            .into_iter()
            .chain(&mut alert.severity)
            .chain(&mut alert.cluster)
            .chain(&mut alert.namespace)
            .chain(&mut alert.service)
            .chain(&mut alert.aws_account)
            .chain(&mut alert.url)
            .for_each(without_nul);
            changed += sqlx::query(
                "INSERT INTO alerts (source, fingerprint, name, summary, severity, cluster, \
                 namespace, service, aws_account, url, started_at, ended_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
                 ON CONFLICT (source, fingerprint, started_at) DO UPDATE \
                 SET ended_at = excluded.ended_at \
                 WHERE alerts.ended_at IS NULL AND excluded.ended_at IS NOT NULL",
            )
            .bind(&alert.source)
            .bind(&alert.fingerprint)
            .bind(&alert.name)
            .bind(&alert.summary)
            .bind(&alert.severity)
            .bind(&alert.cluster)
            .bind(&alert.namespace)
            .bind(&alert.service)
            .bind(&alert.aws_account)
            .bind(&alert.url)
            .bind(unix_millis(alert.started_at))
            .bind(alert.ended_at.map(unix_millis))
            .execute(&mut *tx)
            .await?
            .rows_affected();
            // A repeat still says the alert is firing, so it counts as sent
            // even though it changes nothing else.
            sqlx::query(
                "UPDATE alerts SET last_sent_at = $1 \
                 WHERE source = $2 AND fingerprint = $3 AND started_at = $4",
            )
            .bind(sent_at)
            .bind(&alert.source)
            .bind(&alert.fingerprint)
            .bind(unix_millis(alert.started_at))
            .execute(&mut *tx)
            .await?;
            // One fingerprint fires once at a time, so a later copy means an
            // earlier one ended, even if its resolution never came, as when
            // Prometheus restarts and fires a still-true alert again.
            changed += sqlx::query(
                "UPDATE alerts SET ended_at = (SELECT MIN(later.started_at) FROM alerts later \
                 WHERE later.source = alerts.source AND later.fingerprint = alerts.fingerprint \
                 AND later.started_at > alerts.started_at) \
                 WHERE source = $1 AND fingerprint = $2 AND ended_at IS NULL \
                 AND started_at < (SELECT MAX(started_at) FROM alerts \
                 WHERE source = $1 AND fingerprint = $2)",
            )
            .bind(&alert.source)
            .bind(&alert.fingerprint)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        tx.commit().await?;
        Ok(changed)
    }

    /// Ends each open Alertmanager or Grafana alert last sent before
    /// `cutoff`, at when it was last sent. Both send a firing alert again at
    /// every repeat interval, so one that stops coming lost its resolution,
    /// as when Alertmanager restarts. PagerDuty sends no repeats. Returns
    /// how many ended.
    pub async fn end_silent_alerts(&self, cutoff: OffsetDateTime) -> anyhow::Result<u64> {
        let mut tx = self.begin_write().await?;
        let ended = sqlx::query(
            "UPDATE alerts SET ended_at = last_sent_at \
             WHERE ended_at IS NULL AND source IN ('alertmanager', 'grafana') \
             AND last_sent_at < $1",
        )
        .bind(unix_millis(cutoff))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(ended)
    }

    /// What a channel was told about an alert so far, latest check first.
    pub async fn notifications(
        &self,
        alert_id: i64,
        channel: &str,
    ) -> anyhow::Result<Vec<Notification>> {
        let rows = sqlx::query(
            "SELECT stage, causes, posted FROM notifications \
             WHERE alert_id = $1 AND channel = $2 ORDER BY stage DESC",
        )
        .bind(alert_id)
        .bind(channel)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                let causes: String = row.try_get("causes")?;
                Ok(Notification {
                    stage: row.try_get("stage")?,
                    causes: causes
                        .split(',')
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                        .collect(),
                    posted: row.try_get::<i64, _>("posted")? != 0,
                })
            })
            .collect()
    }

    /// Adds a finding to an alert. Earlier ones stay, as its history.
    pub async fn record_finding(&self, alert_id: i64, finding: &Finding) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO alert_findings \
             (alert_id, cause_change, cause, resolution, recorded_by, recorded_at) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(alert_id)
        .bind(finding.cause_change.as_deref())
        .bind(finding.cause.as_deref())
        .bind(finding.resolution.as_deref())
        .bind(&finding.recorded_by)
        .bind(unix_millis(finding.recorded_at))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Every finding recorded for an alert, latest first.
    pub async fn findings(&self, alert_id: i64) -> anyhow::Result<Vec<Finding>> {
        let rows = sqlx::query(
            "SELECT cause_change, cause, resolution, recorded_by, recorded_at \
             FROM alert_findings WHERE alert_id = $1 ORDER BY recorded_at DESC, id DESC",
        )
        .bind(alert_id)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(finding).collect()
    }

    /// The latest finding of each of these alerts that has one.
    pub async fn latest_findings(
        &self,
        alert_ids: &[i64],
    ) -> anyhow::Result<HashMap<i64, Finding>> {
        if alert_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut sql = Sql::new(
            "SELECT alert_id, cause_change, cause, resolution, recorded_by, recorded_at \
             FROM alert_findings WHERE alert_id IN ",
        );
        sql.bind_list(alert_ids.iter().copied());
        sql.push(" ORDER BY recorded_at, id");
        let mut latest = HashMap::new();
        for row in sql.query().fetch_all(&self.pool).await? {
            latest.insert(row.try_get("alert_id")?, finding(&row)?);
        }
        Ok(latest)
    }

    /// Records one check of a channel. A second record of the same check
    /// changes nothing.
    pub async fn record_notification(
        &self,
        alert_id: i64,
        channel: &str,
        notification: &Notification,
        at: OffsetDateTime,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO notifications (alert_id, channel, stage, causes, posted, at) \
             VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING",
        )
        .bind(alert_id)
        .bind(channel)
        .bind(notification.stage)
        .bind(notification.causes.join(","))
        .bind(i64::from(notification.posted))
        .bind(unix_millis(at))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Alerts inside `scope` firing at any time from `since` to `until`,
    /// oldest first, at most `MAX_ALERTS` and one more.
    pub async fn alerts_between(
        &self,
        since: OffsetDateTime,
        until: OffsetDateTime,
        scope: &Scope,
    ) -> anyhow::Result<Vec<StoredAlert>> {
        let mut sql = Sql::new(select_alerts!("WHERE started_at <= "));
        sql.bind(unix_millis(until));
        sql.push(" AND (ended_at IS NULL OR ended_at >= ");
        sql.bind(unix_millis(since));
        sql.push(")");
        if let Scope::Limited(grants) = scope {
            sql.push(" AND ");
            push_alert_grants(&mut sql, grants);
        }
        sql.push(" ORDER BY started_at, id LIMIT ");
        sql.bind(row_limit(MAX_ALERTS));
        let rows = sql.query().fetch_all(&self.pool).await?;
        rows.iter().map(stored_alert).collect()
    }

    /// Every alert that started from `since` to `until` and still fires,
    /// oldest first. Not capped: the notifier must see each one.
    pub async fn firing_since(
        &self,
        since: OffsetDateTime,
        until: OffsetDateTime,
    ) -> anyhow::Result<Vec<StoredAlert>> {
        let rows = sqlx::query(select_alerts!(
            "WHERE ended_at IS NULL AND started_at >= $1 AND started_at <= $2 \
             ORDER BY started_at, id"
        ))
        .bind(unix_millis(since))
        .bind(unix_millis(until))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(stored_alert).collect()
    }

    pub async fn alert(&self, id: i64) -> anyhow::Result<Option<StoredAlert>> {
        let row = sqlx::query(select_alerts!("WHERE id = $1"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(stored_alert).transpose()
    }

    /// Health reports inside `scope` from `since` to `until`, plus each
    /// workload's last report before `since`, which says how it was when
    /// the window opened. Ordered by workload, then time, at most
    /// `MAX_HEALTH_REPORTS` and one more.
    pub async fn health_history(
        &self,
        since: OffsetDateTime,
        until: OffsetDateTime,
        scope: &Scope,
    ) -> anyhow::Result<Vec<HealthReport>> {
        self.health_reports(since, until, |sql| {
            if let Scope::Limited(grants) = scope {
                sql.push(" AND ");
                push_namespace_grants(sql, grants);
            }
        })
        .await
    }

    /// `health_history` for one workload.
    pub async fn workload_health(
        &self,
        since: OffsetDateTime,
        until: OffsetDateTime,
        cluster: &str,
        namespace: &str,
        (kind, name): (&str, &str),
    ) -> anyhow::Result<Vec<HealthReport>> {
        self.health_reports(since, until, |sql| {
            let columns = [
                ("cluster", cluster),
                ("namespace", namespace),
                ("workload_kind", kind),
                ("workload", name),
            ];
            for (column, value) in columns {
                sql.push(&format!(" AND {column} = "));
                sql.bind(value.to_owned());
            }
        })
        .await
    }

    async fn health_reports(
        &self,
        since: OffsetDateTime,
        until: OffsetDateTime,
        narrow: impl FnOnce(&mut Sql),
    ) -> anyhow::Result<Vec<HealthReport>> {
        let mut sql = Sql::new(
            "SELECT cluster, namespace, workload_kind, workload, service, project, status, text, \
             at FROM health WHERE ((at >= ",
        );
        sql.bind(unix_millis(since));
        sql.push(" AND at <= ");
        sql.bind(unix_millis(until));
        sql.push(
            ") OR id = (SELECT before.id FROM health before \
             WHERE before.cluster = health.cluster AND before.namespace = health.namespace \
             AND before.workload_kind = health.workload_kind \
             AND before.workload = health.workload AND before.at < ",
        );
        sql.bind(unix_millis(since));
        sql.push(" ORDER BY before.at DESC, before.id DESC LIMIT 1))");
        narrow(&mut sql);
        sql.push(" ORDER BY cluster, namespace, workload_kind, workload, at, id LIMIT ");
        sql.bind(row_limit(MAX_HEALTH_REPORTS));
        let rows = sql.query().fetch_all(&self.pool).await?;
        rows.iter()
            .map(|row| {
                Ok(HealthReport {
                    cluster: row.try_get("cluster")?,
                    namespace: row.try_get("namespace")?,
                    workload_kind: row.try_get("workload_kind")?,
                    workload: row.try_get("workload")?,
                    service: row.try_get("service")?,
                    project: row.try_get("project")?,
                    status: row.try_get("status")?,
                    text: row.try_get("text")?,
                    at: from_unix_millis(row.try_get("at")?)?,
                })
            })
            .collect()
    }

    /// Names who made changes that were stored as `unknown`. An actor only
    /// attaches to the change with the same source and `raw_ref`; one whose
    /// change hasn't arrived yet is held until it does.
    pub async fn attribute(
        &self,
        source: &Source,
        attributions: Vec<Attribution>,
        now: OffsetDateTime,
    ) -> anyhow::Result<AttributeOutcome> {
        let source = wire_name(source);
        let mut tx = self.begin_write().await?;
        let mut outcome = AttributeOutcome::default();
        for Attribution {
            mut raw_ref,
            mut actor,
            replicas,
        } in attributions
        {
            // Ingest refuses a longer raw_ref, so no change could match it.
            if raw_ref.len() > MAX_KEY_BYTES {
                continue;
            }
            without_nul(&mut raw_ref);
            without_nul(&mut actor);
            cut(&mut actor, MAX_NAME_BYTES);
            let stored: Option<(String, String, Option<String>)> = sqlx::query_as(
                "SELECT actor, kind, diff FROM change_events WHERE source = $1 AND raw_ref = $2",
            )
            .bind(&source)
            .bind(&raw_ref)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some((current, kind, diff)) = stored {
                let proven = replicas.is_none_or(|n| sets_replicas(&kind, diff.as_deref(), n));
                if current != "unknown" || !proven {
                    outcome.unchanged += 1;
                    continue;
                }
                sqlx::query(
                    "UPDATE change_events SET actor = $1 WHERE source = $2 AND raw_ref = $3",
                )
                .bind(&actor)
                .bind(&source)
                .bind(&raw_ref)
                .execute(&mut *tx)
                .await?;
                outcome.attributed += 1;
                continue;
            }
            sqlx::query(
                "INSERT INTO attributions (source, raw_ref, actor, received_at, replicas) \
                 VALUES ($1, $2, $3, $4, $5) ON CONFLICT (source, raw_ref) DO NOTHING",
            )
            .bind(&source)
            .bind(&raw_ref)
            .bind(&actor)
            .bind(unix_millis(now))
            .bind(replicas)
            .execute(&mut *tx)
            .await?;
            outcome.pending += 1;
        }
        tx.commit().await?;
        Ok(outcome)
    }

    /// Deletes held actors received before `cutoff` whose change never came.
    pub async fn expire_pending_actors(&self, cutoff: OffsetDateTime) -> anyhow::Result<u64> {
        let result = sqlx::query("DELETE FROM attributions WHERE received_at < $1")
            .bind(unix_millis(cutoff))
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected())
    }

    /// When Tidemark last heard of a change, per source, cluster and AWS
    /// account, counting only changes inside `scope`.
    pub async fn source_activity(&self, scope: &Scope) -> anyhow::Result<Vec<SourceActivity>> {
        let mut sql = Sql::new(
            "SELECT source, cluster, aws_account, MAX(observed_at) AS last FROM change_events",
        );
        if let Scope::Limited(grants) = scope {
            sql.push(" WHERE ");
            push_grants(&mut sql, grants);
        }
        sql.push(" GROUP BY source, cluster, aws_account");
        let rows = sql.query().fetch_all(&self.pool).await?;
        rows.iter()
            .map(|row| {
                Ok(SourceActivity {
                    source: from_wire_name(row.try_get("source")?)?,
                    cluster: row.try_get("cluster")?,
                    aws_account: row.try_get("aws_account")?,
                    last_event: from_unix_millis(row.try_get("last")?)?,
                })
            })
            .collect()
    }

    /// Every agent that has sent a heartbeat, with what it last said.
    pub async fn agents(&self) -> anyhow::Result<Vec<Agent>> {
        let rows: Vec<(String, i64, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT cluster, last_seen, audit, extra_permissions FROM agents ORDER BY cluster",
        )
        .fetch_all(&self.pool)
        .await?;
        let list = |json: Option<String>| {
            json.map(|json| serde_json::from_str(&json))
                .transpose()
                .context("a stored agent report is not JSON")
        };
        rows.into_iter()
            .map(|(cluster, last_seen, audit, extra_permissions)| {
                Ok(Agent {
                    cluster,
                    last_seen: from_unix_millis(last_seen)?,
                    report: AgentReport {
                        audit: list(audit)?,
                        extra_permissions: list(extra_permissions)?,
                    },
                })
            })
            .collect()
    }

    /// Stores a session begun at `now`, which counts as its first use.
    pub async fn create_session(
        &self,
        token_hash: &str,
        session: &Session,
        now: OffsetDateTime,
        expires_at: OffsetDateTime,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO sessions (token_hash, subject, name, groups, expires_at, last_used) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(token_hash)
        .bind(&session.subject)
        .bind(&session.name)
        .bind(serde_json::to_string(&session.groups)?)
        .bind(unix_millis(expires_at))
        .bind(unix_millis(now))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The session `token_hash` names, unless it has expired or was last
    /// used before `idle_since`. Using it moves its last use to `now`,
    /// written at most once every [`LAST_USED_STEP`] so reads stay reads.
    pub async fn session(
        &self,
        token_hash: &str,
        now: OffsetDateTime,
        idle_since: OffsetDateTime,
    ) -> anyhow::Result<Option<Session>> {
        let row: Option<(String, String, String, i64)> = sqlx::query_as(
            "SELECT subject, name, groups, last_used FROM sessions \
             WHERE token_hash = $1 AND expires_at > $2 AND last_used > $3",
        )
        .bind(token_hash)
        .bind(unix_millis(now))
        .bind(unix_millis(idle_since))
        .fetch_optional(&self.pool)
        .await?;
        let Some((subject, name, groups, last_used)) = row else {
            return Ok(None);
        };
        if last_used <= unix_millis(now - LAST_USED_STEP) {
            sqlx::query("UPDATE sessions SET last_used = $2 WHERE token_hash = $1")
                .bind(token_hash)
                .bind(unix_millis(now))
                .execute(&self.pool)
                .await?;
        }
        Ok(Some(Session {
            subject,
            name,
            groups: serde_json::from_str(&groups).context("stored groups are not JSON")?,
        }))
    }

    pub async fn delete_session(&self, token_hash: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM sessions WHERE token_hash = $1")
            .bind(token_hash)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Deletes sessions that have expired or were last used before
    /// `idle_since`.
    pub async fn expire_sessions(
        &self,
        now: OffsetDateTime,
        idle_since: OffsetDateTime,
    ) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM sessions WHERE expires_at <= $1 OR last_used <= $2")
            .bind(unix_millis(now))
            .bind(unix_millis(idle_since))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn record_read(&self, read: &Read, agent: Option<&AgentRead>) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO read_audit \
             (at, reader, path, status, agent, tool, call, answer, answer_bytes, subject) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(unix_millis(read.at))
        .bind(&read.reader)
        .bind(&read.path)
        .bind(i64::from(read.status))
        .bind(i64::from(agent.is_some()))
        .bind(agent.and_then(|a| a.tool.as_deref()))
        .bind(agent.and_then(|a| a.call.as_deref()))
        .bind(agent.and_then(|a| a.answer.as_deref()))
        .bind(agent.map(|a| i64::try_from(a.answer_bytes).unwrap_or(i64::MAX)))
        .bind(read.subject.as_deref())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Agents' reads in the window, newest first, with what they got back.
    pub async fn agent_reads(
        &self,
        since: OffsetDateTime,
        until: OffsetDateTime,
        limit: u32,
    ) -> anyhow::Result<Vec<(Read, AgentRead)>> {
        type Row = (
            i64,
            String,
            String,
            i64,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT at, reader, path, status, tool, call, answer, COALESCE(answer_bytes, 0) \
             FROM read_audit WHERE agent = 1 AND at >= $1 AND at <= $2 ORDER BY at DESC LIMIT $3",
        )
        .bind(unix_millis(since))
        .bind(unix_millis(until))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(at, reader, path, status, tool, call, answer, bytes)| {
                let read = Read {
                    at: from_unix_millis(at)?,
                    reader,
                    subject: None,
                    path,
                    status: u16::try_from(status).context("stored status is out of range")?,
                };
                let agent = AgentRead {
                    tool,
                    call,
                    answer,
                    answer_bytes: usize::try_from(bytes).unwrap_or_default(),
                };
                Ok((read, agent))
            })
            .collect()
    }

    /// Recorded reads in the window, newest first. `until` is included, so a
    /// read in the same millisecond as the request that lists it shows.
    pub async fn reads(
        &self,
        since: OffsetDateTime,
        until: OffsetDateTime,
        limit: u32,
    ) -> anyhow::Result<Vec<Read>> {
        let rows: Vec<(i64, String, Option<String>, String, i64)> = sqlx::query_as(
            "SELECT at, reader, subject, path, status FROM read_audit \
             WHERE at >= $1 AND at <= $2 ORDER BY at DESC LIMIT $3",
        )
        .bind(unix_millis(since))
        .bind(unix_millis(until))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(at, reader, subject, path, status)| {
                Ok(Read {
                    at: from_unix_millis(at)?,
                    reader,
                    subject,
                    path,
                    status: u16::try_from(status).context("stored status is out of range")?,
                })
            })
            .collect()
    }

    /// How far history for `scope` has been loaded, if a backfill finished.
    pub async fn backfilled_until(&self, scope: &str) -> anyhow::Result<Option<OffsetDateTime>> {
        let done: Option<i64> =
            sqlx::query_scalar("SELECT done_until FROM backfills WHERE scope = $1")
                .bind(scope)
                .fetch_optional(&self.pool)
                .await?;
        done.map(from_unix_millis).transpose()
    }

    /// Records that history for `scope` is loaded up to `done_until`.
    pub async fn set_backfilled_until(
        &self,
        scope: &str,
        done_until: OffsetDateTime,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO backfills (scope, done_until) VALUES ($1, $2) \
             ON CONFLICT (scope) DO UPDATE SET done_until = excluded.done_until",
        )
        .bind(scope)
        .bind(unix_millis(done_until))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Records a heartbeat from the agent for `cluster` and returns the one
    /// before it. A heartbeat more than [`GAP_AFTER`] after the last records
    /// the time between them as a gap.
    /// Stores a heartbeat and returns the one before, refusing with
    /// [`TooManyClusters`] a new cluster once there are [`MAX_CLUSTERS`].
    /// Counted inside the write lock, so heartbeats at once can't pass it.
    pub async fn heartbeat(
        &self,
        cluster: &str,
        report: &AgentReport,
        now: OffsetDateTime,
    ) -> anyhow::Result<Option<OffsetDateTime>> {
        let mut tx = self.begin_write().await?;
        let previous: Option<i64> =
            sqlx::query_scalar("SELECT last_seen FROM agents WHERE cluster = $1")
                .bind(cluster)
                .fetch_optional(&mut *tx)
                .await?;
        let previous = previous.map(from_unix_millis).transpose()?;
        if previous.is_none() {
            let clusters: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agents")
                .fetch_one(&mut *tx)
                .await?;
            if clusters >= MAX_CLUSTERS {
                return Err(TooManyClusters.into());
            }
        }
        sqlx::query(
            "INSERT INTO agents (cluster, last_seen, audit, extra_permissions) \
             VALUES ($1, $2, $3, $4) \
             ON CONFLICT (cluster) DO UPDATE \
             SET last_seen = excluded.last_seen, audit = excluded.audit, \
             extra_permissions = excluded.extra_permissions",
        )
        .bind(cluster)
        .bind(unix_millis(now))
        .bind(
            report
                .audit
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        )
        .bind(
            report
                .extra_permissions
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        )
        .execute(&mut *tx)
        .await?;
        if let Some(previous) = previous.filter(|p| now - *p > GAP_AFTER) {
            sqlx::query("INSERT INTO gaps (cluster, started_at, ended_at) VALUES ($1, $2, $3)")
                .bind(cluster)
                .bind(unix_millis(previous))
                .bind(unix_millis(now))
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(previous)
    }

    /// Gaps that overlap `since..until`, oldest first. A cluster not heard
    /// from for more than [`GAP_AFTER`] before `now` has an open gap.
    pub async fn gaps(
        &self,
        since: OffsetDateTime,
        until: OffsetDateTime,
        now: OffsetDateTime,
    ) -> anyhow::Result<Vec<Gap>> {
        let closed: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT cluster, started_at, ended_at FROM gaps \
             WHERE started_at < $1 AND ended_at > $2",
        )
        .bind(unix_millis(until))
        .bind(unix_millis(since))
        .fetch_all(&self.pool)
        .await?;
        let open: Vec<(String, i64)> = sqlx::query_as(
            "SELECT cluster, last_seen FROM agents WHERE last_seen < $1 AND last_seen < $2",
        )
        .bind(unix_millis(now - GAP_AFTER))
        .bind(unix_millis(until))
        .fetch_all(&self.pool)
        .await?;

        let mut gaps = Vec::with_capacity(closed.len() + open.len());
        for (cluster, from, to) in closed {
            gaps.push(Gap {
                cluster,
                from: from_unix_millis(from)?,
                to: Some(from_unix_millis(to)?),
            });
        }
        for (cluster, from) in open {
            gaps.push(Gap {
                cluster,
                from: from_unix_millis(from)?,
                to: None,
            });
        }
        gaps.sort_by(|a, b| (a.from, &a.cluster).cmp(&(b.from, &b.cluster)));
        Ok(gaps)
    }
}

fn row_to_event(row: &AnyRow) -> anyhow::Result<ChangeEvent> {
    let id: String = row.try_get("id")?;
    let risk: i64 = row.try_get("risk")?;
    Ok(ChangeEvent {
        id: Ulid::from_str(&id).with_context(|| format!("stored change id {id} is not a ULID"))?,
        occurred_at: from_unix_millis(row.try_get("occurred_at")?)?,
        observed_at: from_unix_millis(row.try_get("observed_at")?)?,
        source: from_wire_name(row.try_get("source")?)?,
        kind: from_wire_name(row.try_get("kind")?)?,
        action: row.try_get("action")?,
        actor: row.try_get("actor")?,
        target: Target {
            cluster: row.try_get("cluster")?,
            namespace: row.try_get("namespace")?,
            resource_type: row.try_get("resource_type")?,
            name: row.try_get("name")?,
            aws_account: row.try_get("aws_account")?,
            region: row.try_get("region")?,
            arn: row.try_get("arn")?,
        },
        service: row.try_get("service")?,
        summary: row.try_get("summary")?,
        diff: row
            .try_get::<Option<String>, _>("diff")?
            .map(|d| serde_json::from_str(&d))
            .transpose()?,
        risk: Risk::try_from(u8::try_from(risk)?)?,
        links: row
            .try_get::<Option<String>, _>("links")?
            .map(|l| serde_json::from_str(&l))
            .transpose()?
            .unwrap_or_default(),
        raw_ref: row.try_get("raw_ref")?,
        revisions: row
            .try_get::<Option<String>, _>("revisions")?
            .map(|r| serde_json::from_str(&r))
            .transpose()?
            .unwrap_or_default(),
        found_late: row.try_get::<i64, _>("found_late")? != 0,
        change_set_id: Ulid::from_str(&row.try_get::<String, _>("change_set_id")?)?,
    })
}

fn validate(position: usize, change: &IncomingChange) -> Result<(), IngestError> {
    // raw_ref is half of the duplicate key, so a blank one would drop
    // every later change from the same source as a "duplicate".
    if change.raw_ref.trim().is_empty() {
        return Err(IngestError::Invalid(format!(
            "change {position}: raw_ref is empty"
        )));
    }
    if change.summary.len() > MAX_SUMMARY_BYTES {
        return Err(IngestError::Invalid(format!(
            "change {position}: summary is longer than {MAX_SUMMARY_BYTES} bytes"
        )));
    }
    if change.revisions.len() > MAX_REVISIONS {
        return Err(IngestError::Invalid(format!(
            "change {position}: has more than {MAX_REVISIONS} revisions"
        )));
    }
    if change.raw_ref.len() > MAX_KEY_BYTES {
        return Err(IngestError::Invalid(format!(
            "change {position}: raw_ref is longer than {MAX_KEY_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Makes a change storable in both databases without dropping it, so a
/// value someone chose can't keep their change out of the record: NUL
/// characters, which Postgres can't store, become U+FFFD, a revision too
/// long to index is dropped, a service, action, actor or target field too
/// long is cut, links past the limits are dropped, and a diff too large is
/// replaced by one saying so.
fn normalise(change: &mut IncomingChange) {
    let target = &mut change.target;
    let text = [
        &mut change.action,
        &mut change.actor,
        &mut change.summary,
        &mut change.raw_ref,
    ]
    .into_iter()
    .chain(&mut change.service)
    .chain(&mut change.links)
    .chain(&mut change.revisions)
    .chain(&mut target.cluster)
    .chain(&mut target.namespace)
    .chain(&mut target.resource_type)
    .chain(&mut target.name)
    .chain(&mut target.aws_account)
    .chain(&mut target.region)
    .chain(&mut target.arn);
    text.for_each(without_nul);
    change.revisions.retain(|r| r.len() <= MAX_KEY_BYTES);
    if let Some(service) = &mut change.service {
        cut(service, MAX_KEY_BYTES);
    }
    let target = &mut change.target;
    [&mut change.action, &mut change.actor]
        .into_iter()
        .chain(&mut target.cluster)
        .chain(&mut target.namespace)
        .chain(&mut target.resource_type)
        .chain(&mut target.name)
        .chain(&mut target.aws_account)
        .chain(&mut target.region)
        .chain(&mut target.arn)
        .for_each(|text| cut(text, MAX_NAME_BYTES));
    change.links.retain(|link| link.len() <= MAX_LINK_BYTES);
    change.links.truncate(MAX_LINKS);
    if change
        .diff
        .as_ref()
        .is_some_and(|diff| diff.to_string().len() > MAX_DIFF_BYTES)
    {
        change.diff = Some(serde_json::json!([{
            "op": "replace",
            "path": "/diff",
            "value": format!("over {} KiB, not kept", MAX_DIFF_BYTES / 1024),
        }]));
    }
}

/// Cuts `text` to at most `max` bytes, at a character boundary.
fn cut(text: &mut String, max: usize) {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
}

/// Replaces NUL characters, which Postgres can't store in text, with U+FFFD.
fn without_nul(text: &mut String) {
    if text.contains('\0') {
        *text = text.replace('\0', "\u{fffd}");
    }
}

/// The change set for a change's revisions, created on first sight. Change
/// sets are joined on exact revisions only, never on events that merely look
/// related. A change whose revisions belong to several sets bridges them: the
/// oldest set takes in the others, events and revisions both.
async fn change_set_for(
    tx: &mut Transaction<'_, Any>,
    revisions: &[String],
) -> Result<Ulid, IngestError> {
    let mut known = std::collections::BTreeSet::new();
    for revision in revisions {
        let id: Option<String> =
            sqlx::query_scalar("SELECT id FROM change_sets WHERE revision = $1")
                .bind(revision)
                .fetch_optional(&mut **tx)
                .await?;
        known.extend(id);
    }
    // ULIDs sort by time, so the first is the oldest set.
    let mut known = known.into_iter();
    let id = known.next().unwrap_or_else(|| Ulid::generate().to_string());
    for absorbed in known {
        sqlx::query("UPDATE change_events SET change_set_id = $1 WHERE change_set_id = $2")
            .bind(&id)
            .bind(&absorbed)
            .execute(&mut **tx)
            .await?;
        sqlx::query("UPDATE change_sets SET id = $1 WHERE id = $2")
            .bind(&id)
            .bind(&absorbed)
            .execute(&mut **tx)
            .await?;
    }
    for revision in revisions {
        sqlx::query(
            "INSERT INTO change_sets (revision, id) VALUES ($1, $2) ON CONFLICT (revision) DO NOTHING",
        )
        .bind(revision)
        .bind(&id)
        .execute(&mut **tx)
        .await?;
    }
    Ulid::from_str(&id).map_err(|e| IngestError::Database(sqlx::Error::Decode(Box::new(e))))
}

/// The actor held for a change stored as `unknown`, removed as it's used.
async fn take_pending_actor(
    tx: &mut Transaction<'_, Any>,
    event: &ChangeEvent,
) -> Result<Option<String>, sqlx::Error> {
    if event.actor != "unknown" {
        return Ok(None);
    }
    let source = wire_name(&event.source);
    let held: Option<(String, Option<i64>)> = sqlx::query_as(
        "SELECT actor, replicas FROM attributions WHERE source = $1 AND raw_ref = $2",
    )
    .bind(&source)
    .bind(&event.raw_ref)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((actor, replicas)) = held else {
        return Ok(None);
    };
    sqlx::query("DELETE FROM attributions WHERE source = $1 AND raw_ref = $2")
        .bind(&source)
        .bind(&event.raw_ref)
        .execute(&mut **tx)
        .await?;
    let diff = event.diff.as_ref().map(serde_json::Value::to_string);
    let proven =
        replicas.is_none_or(|n| sets_replicas(&wire_name(&event.kind), diff.as_deref(), n));
    Ok(proven.then_some(actor))
}

/// Inserts the event and returns `false` if the same source and `raw_ref`
/// was already stored.
async fn insert(tx: &mut Transaction<'_, Any>, event: &ChangeEvent) -> Result<bool, sqlx::Error> {
    let target = &event.target;
    let result = sqlx::query(
        "INSERT INTO change_events (id, occurred_at, observed_at, source, kind, action, actor, \
         cluster, namespace, resource_type, name, aws_account, region, arn, service, summary, \
         diff, risk, links, raw_ref, revisions, found_late, change_set_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23) \
         ON CONFLICT (source, raw_ref) DO NOTHING",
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
    .bind(
        (!event.revisions.is_empty())
            .then(|| serde_json::to_string(&event.revisions).ok())
            .flatten(),
    )
    .bind(i64::from(event.found_late))
    .bind(event.change_set_id.to_string())
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// The serde name of a unit enum variant, such as `cloudtrail`.
/// The SQL form of `Scope::allows`: a change is visible when any grant
/// covers it, and nothing is when there are no grants.
fn push_grants(sql: &mut Sql, grants: &Grants) {
    sql.push("(1 = 0");
    push_cluster_grants(sql, grants);
    if !grants.aws_accounts.is_empty() {
        sql.push(" OR aws_account IN ");
        sql.bind_list(grants.aws_accounts.iter().cloned());
    }
    let paths = [Source::Gitlab, Source::Github]
        .into_iter()
        .flat_map(|source| {
            grants
                .paths(source)
                .into_iter()
                .flatten()
                .map(move |path| (source, path))
        });
    for (source, path) in paths {
        // A path covers itself and what is under it, as `teams::covers` says.
        // Postgres has no substr for a BIGINT length, hence the cast.
        let under = format!("{path}/");
        sql.push(" OR (source = ");
        sql.bind(wire_name(&source));
        sql.push(" AND (name = ");
        sql.bind(path.clone());
        sql.push(" OR substr(name, 1, CAST(");
        sql.bind(i64::try_from(under.chars().count()).unwrap_or(i64::MAX));
        sql.push(" AS INTEGER)) = ");
        sql.bind(under);
        sql.push("))");
    }
    sql.push(")");
}

/// The SQL form of `alerts::visible`: an alert with a namespace needs that
/// namespace, one with only a cluster needs the whole cluster, and one with
/// neither needs its AWS account.
fn push_alert_grants(sql: &mut Sql, grants: &Grants) {
    sql.push("(1 = 0");
    push_cluster_grants(sql, grants);
    if !grants.aws_accounts.is_empty() {
        sql.push(" OR (cluster IS NULL AND aws_account IN ");
        sql.bind_list(grants.aws_accounts.iter().cloned());
        sql.push(")");
    }
    sql.push(")");
}

/// The SQL form of `Scope::sees_namespace`.
fn push_namespace_grants(sql: &mut Sql, grants: &Grants) {
    sql.push("(1 = 0");
    push_cluster_grants(sql, grants);
    sql.push(")");
}

/// ` OR` a match for each cluster grant. A grant of some namespaces never
/// matches a row with no namespace.
fn push_cluster_grants(sql: &mut Sql, grants: &Grants) {
    for (cluster, namespaces) in &grants.clusters {
        sql.push(" OR (cluster = ");
        sql.bind(cluster.clone());
        if let Some(namespaces) = namespaces {
            sql.push(" AND namespace IN ");
            sql.bind_list(namespaces.iter().cloned());
        }
        sql.push(")");
    }
}

/// `max` and one more, as a bind value for `LIMIT`.
fn row_limit(max: usize) -> i64 {
    i64::try_from(max).map_or(i64::MAX, |max| max + 1)
}

fn wire_name<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        _ => unreachable!("only unit enum variants are stored by wire name"),
    }
}

fn from_wire_name<T: DeserializeOwned>(name: String) -> anyhow::Result<T> {
    serde_json::from_value(serde_json::Value::String(name)).context("stored enum value is unknown")
}

/// Whether a stored change is a scale that set replicas to exactly `n` and
/// changed nothing else. A scale that wrote nothing answers with an earlier
/// version, so this is the only check that its change is the one it made.
fn sets_replicas(kind: &str, diff: Option<&str>, n: i64) -> bool {
    let Some(ops) = diff.and_then(|d| serde_json::from_str::<Vec<serde_json::Value>>(d).ok())
    else {
        return false;
    };
    // The agent's diffs hold `test` ops with the old values; they change nothing.
    let writes: Vec<_> = ops.iter().filter(|op| op["op"] != "test").collect();
    kind == wire_name(&Kind::Scale)
        && matches!(writes.as_slice(), [op]
            if op["path"] == "/replicas"
                && matches!(op["op"].as_str(), Some("replace" | "add"))
                && op["value"].as_i64() == Some(n))
}

fn from_unix_millis(millis: i64) -> anyhow::Result<OffsetDateTime> {
    Ok(OffsetDateTime::from_unix_timestamp_nanos(
        i128::from(millis) * 1_000_000,
    )?)
}

fn unix_millis(t: OffsetDateTime) -> i64 {
    // Incoming times are limited to years 0000 to 9999, well inside i64.
    i64::try_from(t.unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX)
}

#[cfg(test)]
pub(crate) mod tests {
    #[tokio::test]
    async fn backfill_progress_is_kept_per_scope() {
        let store = memory_store().await;
        assert_eq!(
            store
                .backfilled_until("cloudtrail:eu-west-1")
                .await
                .unwrap(),
            None
        );
        let first = time::macros::datetime!(2026-12-30 09:00 UTC);
        let later = time::macros::datetime!(2026-12-31 09:00 UTC);
        store
            .set_backfilled_until("cloudtrail:eu-west-1", first)
            .await
            .unwrap();
        store
            .set_backfilled_until("cloudtrail:eu-west-1", later)
            .await
            .unwrap();
        assert_eq!(
            store
                .backfilled_until("cloudtrail:eu-west-1")
                .await
                .unwrap(),
            Some(later)
        );
        assert_eq!(
            store
                .backfilled_until("cloudtrail:us-east-1")
                .await
                .unwrap(),
            None
        );
    }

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
            "revisions": revision.into_iter().collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn oversized_fields_are_cut_or_dropped_never_the_change() {
        let store = memory_store().await;
        let mut change = incoming(Source::Kubernetes, "k8s:big", None);
        change.actor = "é".repeat(MAX_NAME_BYTES);
        change.target.name = Some("n".repeat(MAX_NAME_BYTES + 1));
        change.links = (0..20).map(|i| format!("https://ci.test/{i}")).collect();
        change
            .links
            .insert(0, format!("https://ci.test/{}", "x".repeat(MAX_LINK_BYTES)));
        change.diff = Some(serde_json::json!([{
            "op": "replace", "path": "/data/blob", "value": "v".repeat(MAX_DIFF_BYTES),
        }]));
        store
            .ingest(vec![change], datetime!(2026-12-30 02:15 UTC))
            .await
            .unwrap();
        let stored = stored_by_ref(&store, "k8s:big").await;
        // Cut at a character boundary, so never past the limit.
        assert_eq!(stored.actor.len(), MAX_NAME_BYTES);
        assert_eq!(stored.target.name.map(|n| n.len()), Some(MAX_NAME_BYTES));
        assert_eq!(stored.links.len(), MAX_LINKS);
        assert_eq!(stored.links[0], "https://ci.test/0");
        assert_eq!(
            stored.diff,
            Some(serde_json::json!([
                {"op": "replace", "path": "/diff", "value": "over 256 KiB, not kept"}
            ]))
        );
    }

    #[tokio::test]
    async fn values_postgres_cant_store_never_drop_a_change() {
        let store = memory_store().await;
        let mut change = incoming(Source::Kubernetes, "k8s:nul", Some("rev-1"));
        change.summary = "data.a: x\0y".into();
        change.target.name = Some("web\0".into());
        change.target.arn = Some("arn:aws:s3:::web\0".into());
        change.revisions.push("r".repeat(MAX_KEY_BYTES + 1));
        change.service = Some("é".repeat(MAX_KEY_BYTES));
        store
            .ingest(vec![change], datetime!(2026-12-30 02:15 UTC))
            .await
            .unwrap();
        let stored = stored_by_ref(&store, "k8s:nul").await;
        assert_eq!(stored.summary, "data.a: x\u{fffd}y");
        assert_eq!(stored.target.name.as_deref(), Some("web\u{fffd}"));
        assert_eq!(
            stored.target.arn.as_deref(),
            Some("arn:aws:s3:::web\u{fffd}")
        );
        assert_eq!(stored.revisions, ["rev-1"]);
        assert_eq!(
            stored.service.as_ref().map(String::len),
            Some(MAX_KEY_BYTES)
        );
    }

    #[tokio::test]
    async fn values_postgres_refuses_are_told_apart_from_failures() {
        let store = memory_store().await;
        let refused = sqlx::query("SELECT CAST($1 AS TEXT)")
            .bind("a\0b")
            .execute(&store.pool)
            .await;
        if store.postgres {
            let err = refused.unwrap_err();
            assert!(unstorable(&err), "{err}");
            assert!(matches!(IngestError::from(err), IngestError::Invalid(_)));
        } else {
            refused.unwrap();
        }
    }

    #[tokio::test]
    async fn health_and_alerts_keep_text_postgres_cant_store() {
        let store = memory_store().await;
        let report = HealthReport {
            cluster: "prod".into(),
            namespace: "shop".into(),
            workload_kind: "Deployment".into(),
            workload: "web".into(),
            service: "web".into(),
            project: None,
            status: "failing".into(),
            text: "Back-off \0 restarting".into(),
            at: datetime!(2026-12-30 00:00 UTC),
        };
        assert_eq!(store.record_health(&[report]).await.unwrap(), 1);
    }

    /// A store of its own for one test: in-memory SQLite, or a new schema
    /// on the Postgres server that `TIDEMARK_TEST_POSTGRES_URL` names, so
    /// `just test-postgres` runs every test on Postgres too.
    #[tokio::test]
    async fn alert_and_health_reads_stop_one_past_their_limit() {
        let store = memory_store().await;
        fill_past_the_limits(&store).await;
        let (since, until) = (
            datetime!(2026-12-30 00:00 UTC),
            datetime!(2026-12-31 00:00 UTC),
        );
        let alerts = store
            .alerts_between(since, until, &Scope::All)
            .await
            .unwrap();
        assert_eq!(alerts.len(), MAX_ALERTS + 1);
        let health = store
            .health_history(since, until, &Scope::All)
            .await
            .unwrap();
        assert_eq!(health.len(), MAX_HEALTH_REPORTS + 1);
        let refused = crate::api::at_most(alerts, MAX_ALERTS, "alerts").unwrap_err();
        assert!(
            format!("{refused:?}").contains("more than 5000 alerts"),
            "{refused:?}"
        );
        // The notifier is not capped: it must see every firing alert.
        let firing = store.firing_since(since, until).await.unwrap();
        assert_eq!(firing.len(), MAX_ALERTS + 5);
    }

    /// A store holding more alerts and health reports than a read may
    /// return, none of which any team can see.
    async fn fill_past_the_limits(store: &Store) {
        sqlx::query(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < $1) \
             INSERT INTO alerts (source, fingerprint, name, summary, started_at) \
             SELECT 'test', 'f' || i, 'A', '', 1798588800000 FROM n",
        )
        .bind(i64::try_from(MAX_ALERTS + 5).unwrap())
        .execute(&store.pool)
        .await
        .unwrap();
        sqlx::query(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < $1) \
             INSERT INTO health (cluster, namespace, workload_kind, workload, service, status, \
             text, at) SELECT 'c', 'ns', 'Deployment', 'w' || i, 'w', 'failing', '', \
             1798588800000 FROM n",
        )
        .bind(i64::try_from(MAX_HEALTH_REPORTS + 5).unwrap())
        .execute(&store.pool)
        .await
        .unwrap();
    }

    /// Alerts in, beside and over the namespace `prod/shop`, one for AWS
    /// account 111122223333 alone and one for it inside cluster `dev`, and
    /// health reports for two workloads in `shop` and one in `search`.
    async fn record_one_of_each(store: &Store, at: OffsetDateTime) {
        let in_shop = alert("in-shop", at, None);
        let in_search = Alert {
            namespace: Some("search".into()),
            ..alert("in-search", at, None)
        };
        let whole_cluster = Alert {
            namespace: None,
            ..alert("whole-cluster", at, None)
        };
        let account = Alert {
            cluster: None,
            namespace: None,
            aws_account: Some("111122223333".into()),
            ..alert("account", at, None)
        };
        let account_in_cluster = Alert {
            cluster: Some("dev".into()),
            namespace: None,
            aws_account: Some("111122223333".into()),
            ..alert("account-in-cluster", at, None)
        };
        store
            .record_alerts(&[
                in_shop,
                in_search,
                whole_cluster,
                account,
                account_in_cluster,
            ])
            .await
            .unwrap();
        let report = |namespace: &str, workload: &str| HealthReport {
            cluster: "prod".into(),
            namespace: namespace.into(),
            workload_kind: "Deployment".into(),
            workload: workload.into(),
            service: workload.into(),
            project: None,
            status: "failing".into(),
            text: String::new(),
            at,
        };
        store
            .record_health(&[
                report("shop", "web"),
                report("shop", "api"),
                report("search", "web"),
            ])
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn the_read_limits_count_only_what_the_reader_may_see() {
        let store = memory_store().await;
        fill_past_the_limits(&store).await;
        let (since, until) = (
            datetime!(2026-12-30 00:00 UTC),
            datetime!(2026-12-31 00:00 UTC),
        );
        record_one_of_each(&store, datetime!(2026-12-30 01:00 UTC)).await;
        let scope = |namespaces: Option<&[&str]>| {
            Scope::Limited(Grants {
                clusters: [(
                    "prod".to_owned(),
                    namespaces.map(|n| n.iter().map(|&n| n.to_owned()).collect()),
                )]
                .into(),
                aws_accounts: ["111122223333".to_owned()].into(),
                ..Grants::default()
            })
        };
        let seen = |alerts: Vec<StoredAlert>| -> Vec<String> {
            alerts.into_iter().map(|a| a.alert.fingerprint).collect()
        };
        let shop = scope(Some(&["shop"]));
        assert_eq!(
            seen(store.alerts_between(since, until, &shop).await.unwrap()),
            ["in-shop", "account"]
        );
        assert_eq!(
            seen(
                store
                    .alerts_between(since, until, &scope(None))
                    .await
                    .unwrap()
            ),
            ["in-shop", "in-search", "whole-cluster", "account"]
        );
        let workloads = |reports: Vec<HealthReport>| -> Vec<(String, String)> {
            reports
                .into_iter()
                .map(|r| (r.namespace, r.workload))
                .collect()
        };
        assert_eq!(
            workloads(store.health_history(since, until, &shop).await.unwrap()),
            [("shop".into(), "api".into()), ("shop".into(), "web".into())]
        );
        assert_eq!(
            workloads(
                store
                    .workload_health(since, until, "prod", "shop", ("Deployment", "web"))
                    .await
                    .unwrap()
            ),
            [("shop".into(), "web".into())]
        );
    }

    impl Store {
        /// Makes every read audit insert fail, as a full disk would.
        pub(crate) async fn break_read_audit(&self) {
            sqlx::query("DROP TABLE read_audit")
                .execute(&self.pool)
                .await
                .unwrap();
        }
    }

    pub(crate) async fn memory_store() -> Store {
        let Ok(url) = std::env::var("TIDEMARK_TEST_POSTGRES_URL") else {
            return Store::connect("sqlite::memory:").await.unwrap();
        };
        sqlx::any::install_default_drivers();
        let schema = format!("test_{}", Ulid::generate()).to_lowercase();
        let mut admin = <sqlx::AnyConnection as sqlx::Connection>::connect(&url)
            .await
            .unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
            .execute(&mut admin)
            .await
            .unwrap();
        let join = if url.contains('?') { '&' } else { '?' };
        Store::connect(&format!("{url}{join}options=-c%20search_path%3D{schema}"))
            .await
            .unwrap()
    }

    pub(crate) async fn stored_by_ref(store: &Store, raw_ref: &str) -> ChangeEvent {
        let row = sqlx::query("SELECT * FROM change_events WHERE raw_ref = $1")
            .bind(raw_ref)
            .fetch_one(&store.pool)
            .await
            .unwrap();
        row_to_event(&row).unwrap()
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
    async fn found_late_round_trips_through_the_store() {
        let store = memory_store().await;
        let mut late = incoming(Source::Kubernetes, "k8s:late", None);
        late.found_late = true;
        let on_time = incoming(Source::Kubernetes, "k8s:on-time", None);
        store.ingest(vec![late, on_time], NOW).await.unwrap();

        assert!(stored_by_ref(&store, "k8s:late").await.found_late);
        assert!(!stored_by_ref(&store, "k8s:on-time").await.found_late);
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
    async fn bridging_event_merges_change_sets() {
        let store = memory_store().await;
        let mut pipeline = incoming(Source::Gitlab, "gl:pipeline", Some("9f2c4e1"));
        pipeline
            .revisions
            .push("gitlab-pipeline:gitlab.example.com/42".into());
        store
            .ingest(
                vec![
                    incoming(Source::Gitlab, "gl:merge", Some("9f2c4e1")),
                    incoming(Source::Kubernetes, "k8s:rollout", Some("sha256:abc")),
                    incoming(
                        Source::Gitlab,
                        "gl:job",
                        Some("gitlab-pipeline:gitlab.example.com/42"),
                    ),
                ],
                NOW,
            )
            .await
            .unwrap();
        let before = change_set_ids(&store).await;
        assert_ne!(before[0].1, before[1].1);

        let mut rollout_commit = incoming(Source::Kubernetes, "k8s:annotated", Some("sha256:abc"));
        rollout_commit.revisions.push("9f2c4e1".into());
        store
            .ingest(vec![pipeline, rollout_commit], NOW)
            .await
            .unwrap();

        let after = change_set_ids(&store).await;
        let sets: std::collections::HashSet<_> = after.iter().map(|(_, id)| id).collect();
        assert_eq!(sets.len(), 1, "{after:?}");
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(DISTINCT id) FROM change_sets")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[tokio::test]
    async fn too_many_revisions_are_refused() {
        let store = memory_store().await;
        let mut change = incoming(Source::Gitlab, "gl:many", None);
        change.revisions = (0..9).map(|i| format!("rev-{i}")).collect();
        let err = store.ingest(vec![change], NOW).await.unwrap_err();
        assert!(
            matches!(&err, IngestError::Invalid(m) if m == "change 1: has more than 8 revisions"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn migration_keeps_existing_revisions() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for sql in [
            include_str!("../migrations/sqlite/0001_change_events.sql"),
            include_str!("../migrations/sqlite/0002_change_sets.sql"),
            include_str!("../migrations/sqlite/0003_found_late_and_gaps.sql"),
            include_str!("../migrations/sqlite/0004_attributions.sql"),
        ] {
            sqlx::raw_sql(sql).execute(&pool).await.unwrap();
        }
        sqlx::raw_sql(
            "INSERT INTO change_events (id, occurred_at, observed_at, source, kind, action, \
             actor, summary, risk, raw_ref, revision, change_set_id) VALUES \
             ('01J0', 0, 0, 'gitlab', 'deploy', 'update', 'unknown', 's', 40, 'a', 'rev \"1\"', 'set'), \
             ('01J1', 0, 0, 'gitlab', 'deploy', 'update', 'unknown', 's', 40, 'b', NULL, 'set2')",
        )
        .execute(&pool)
        .await
        .unwrap();

        sqlx::raw_sql(include_str!("../migrations/sqlite/0005_revisions.sql"))
            .execute(&pool)
            .await
            .unwrap();

        let rows: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT raw_ref, revisions FROM change_events ORDER BY raw_ref")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            rows,
            [
                ("a".to_owned(), Some(r#"["rev \"1\""]"#.to_owned())),
                ("b".to_owned(), None)
            ]
        );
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

    fn window() -> ChangeQuery {
        ChangeQuery {
            since: datetime!(2026-12-30 00:00:00 UTC),
            until: datetime!(2026-12-31 00:00:00 UTC),
            source: None,
            cluster: None,
            namespace: None,
            service: None,
            aws_account: None,
            resource: None,
            actor: None,
            limit: 100,
        }
    }

    fn at(mut change: IncomingChange, hour: u8, minute: u8) -> IncomingChange {
        change.occurred_at = datetime!(2026-12-30 00:00:00 UTC)
            + time::Duration::hours(hour.into())
            + time::Duration::minutes(minute.into());
        change
    }

    #[tokio::test]
    async fn filters_by_each_field() {
        let store = memory_store().await;
        let base = incoming(Source::Kubernetes, "base", None);
        let mut by_service = incoming(Source::Kubernetes, "svc", None);
        by_service.service = Some("payments".into());
        let mut by_namespace = incoming(Source::Kubernetes, "ns", None);
        by_namespace.target.namespace = Some("billing".into());
        let mut by_account = incoming(Source::Cloudtrail, "acct", None);
        by_account.target.aws_account = Some("123456789012".into());
        let mut by_actor = incoming(Source::Gitlab, "actor", None);
        by_actor.actor = "dana".into();
        let mut by_resource = incoming(Source::Cloudtrail, "res", None);
        by_resource.target.arn = Some("arn:aws:ec2:eu-west-1:1:security-group/sg-1".into());
        store
            .ingest(
                vec![
                    base,
                    by_service,
                    by_namespace,
                    by_account,
                    by_actor,
                    by_resource,
                ],
                NOW,
            )
            .await
            .unwrap();

        let refs =
            |events: Vec<ChangeEvent>| events.into_iter().map(|e| e.raw_ref).collect::<Vec<_>>();
        let q = window();
        let cases = [
            (
                ChangeQuery {
                    service: Some("payments".into()),
                    ..q.clone()
                },
                "svc",
            ),
            (
                ChangeQuery {
                    namespace: Some("billing".into()),
                    ..q.clone()
                },
                "ns",
            ),
            (
                ChangeQuery {
                    aws_account: Some("123456789012".into()),
                    ..q.clone()
                },
                "acct",
            ),
            (
                ChangeQuery {
                    actor: Some("dana".into()),
                    ..q.clone()
                },
                "actor",
            ),
            (
                ChangeQuery {
                    resource: Some("arn:aws:ec2:eu-west-1:1:security-group/sg-1".into()),
                    ..q.clone()
                },
                "res",
            ),
        ];
        for (query, expected) in cases {
            assert_eq!(
                refs(store.changes(&query, &Scope::All).await.unwrap()),
                [expected],
                "{query:?}"
            );
        }
        let by_source = ChangeQuery {
            source: Some(Source::Gitlab),
            ..q.clone()
        };
        assert_eq!(
            refs(store.changes(&by_source, &Scope::All).await.unwrap()),
            ["actor"]
        );
        let by_cluster = ChangeQuery {
            cluster: Some("prod-eu-1".into()),
            ..q
        };
        assert_eq!(
            store.changes(&by_cluster, &Scope::All).await.unwrap().len(),
            6
        );
    }

    #[tokio::test]
    async fn changes_sort_by_occurred_at_not_arrival() {
        let store = memory_store().await;
        store
            .ingest(
                vec![at(incoming(Source::Kubernetes, "newer", None), 2, 0)],
                NOW,
            )
            .await
            .unwrap();
        store
            .ingest(
                vec![at(
                    incoming(Source::Cloudtrail, "older-but-late", None),
                    1,
                    0,
                )],
                NOW + time::Duration::minutes(5),
            )
            .await
            .unwrap();

        let refs: Vec<_> = store
            .changes(&window(), &Scope::All)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.raw_ref)
            .collect();
        assert_eq!(refs, ["newer", "older-but-late"]);
    }

    #[tokio::test]
    async fn respects_time_window_and_limit() {
        let store = memory_store().await;
        store
            .ingest(
                vec![
                    at(incoming(Source::Kubernetes, "a", None), 1, 0),
                    at(incoming(Source::Kubernetes, "b", None), 2, 0),
                    at(incoming(Source::Kubernetes, "c", None), 3, 0),
                ],
                NOW,
            )
            .await
            .unwrap();

        let until_c = ChangeQuery {
            until: datetime!(2026-12-30 03:00:00 UTC),
            ..window()
        };
        let refs: Vec<_> = store
            .changes(&until_c, &Scope::All)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.raw_ref)
            .collect();
        assert_eq!(refs, ["b", "a"]);

        let newest_two = ChangeQuery {
            limit: 2,
            ..window()
        };
        let refs: Vec<_> = store
            .changes(&newest_two, &Scope::All)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.raw_ref)
            .collect();
        assert_eq!(refs, ["c", "b"]);
    }

    #[tokio::test]
    async fn round_trips_every_field() {
        let store = memory_store().await;
        let mut full = incoming(Source::Cloudtrail, "ct:full", Some("rev-9"));
        full.target.resource_type = Some("security-group".into());
        full.target.name = Some("sg-1".into());
        full.target.aws_account = Some("123456789012".into());
        full.target.region = Some("eu-west-1".into());
        full.target.arn = Some("arn:aws:ec2:eu-west-1:123456789012:security-group/sg-1".into());
        full.diff = Some(json!({"ingress": {"removed": [5432]}}));
        full.links = vec!["https://console.aws.amazon.com/cloudtrail".into()];
        store.ingest(vec![full.clone()], NOW).await.unwrap();

        let stored = store
            .changes(&window(), &Scope::All)
            .await
            .unwrap()
            .remove(0);
        let expected = ChangeEvent::from_incoming(full, stored.id, NOW, stored.change_set_id);
        assert_eq!(stored, expected);
        assert_eq!(store.change(stored.id).await.unwrap(), Some(expected));
        assert_eq!(store.change(Ulid::nil()).await.unwrap(), None);
    }

    #[tokio::test]
    async fn deletes_only_changes_older_than_cutoff() {
        let store = memory_store().await;
        store
            .ingest(
                vec![
                    at(incoming(Source::Kubernetes, "old", None), 1, 0),
                    at(incoming(Source::Kubernetes, "new", None), 3, 0),
                ],
                NOW,
            )
            .await
            .unwrap();

        let deleted = store
            .delete_older_than(&everything_before(datetime!(2026-12-30 02:00:00 UTC)))
            .await
            .unwrap();

        assert_eq!(deleted, 1);
        let refs: Vec<_> = store
            .changes(&window(), &Scope::All)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.raw_ref)
            .collect();
        assert_eq!(refs, ["new"]);
    }

    fn everything_before(cutoff: OffsetDateTime) -> Cutoffs {
        Cutoffs {
            default: cutoff,
            by_source: Vec::new(),
        }
    }

    #[tokio::test]
    async fn each_source_keeps_changes_for_its_own_retention() {
        let store = memory_store().await;
        store
            .ingest(
                vec![
                    at(incoming(Source::Kubernetes, "k8s-1h", None), 1, 0),
                    at(incoming(Source::Kubernetes, "k8s-3h", None), 3, 0),
                    at(incoming(Source::Cloudtrail, "aws-1h", None), 1, 0),
                    at(incoming(Source::Gitlab, "gitlab-1h", None), 1, 0),
                    at(incoming(Source::Gitlab, "gitlab-0h", None), 0, 30),
                ],
                NOW,
            )
            .await
            .unwrap();

        // Kubernetes keeps from 02:00, CloudTrail from 00:00, the rest from 00:45.
        let cutoffs = Cutoffs {
            default: datetime!(2026-12-30 00:45 UTC),
            by_source: vec![
                (Source::Kubernetes, datetime!(2026-12-30 02:00 UTC)),
                (Source::Cloudtrail, datetime!(2026-12-30 00:00 UTC)),
            ],
        };
        let deleted = store.delete_older_than(&cutoffs).await.unwrap();

        assert_eq!(deleted, 2);
        let mut refs: Vec<_> = store
            .changes(&window(), &Scope::All)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.raw_ref)
            .collect();
        refs.sort();
        assert_eq!(refs, ["aws-1h", "gitlab-1h", "k8s-3h"]);
    }

    fn alert(
        fingerprint: &str,
        started_at: OffsetDateTime,
        ended_at: Option<OffsetDateTime>,
    ) -> Alert {
        Alert {
            source: "alertmanager".into(),
            fingerprint: fingerprint.into(),
            name: "OrdersDown".into(),
            summary: "orders has no ready pods".into(),
            severity: Some("critical".into()),
            cluster: Some("prod".into()),
            namespace: Some("shop".into()),
            service: Some("orders".into()),
            aws_account: None,
            url: None,
            started_at,
            ended_at,
        }
    }

    #[tokio::test]
    async fn an_alert_is_stored_once_and_resolves_once() {
        let store = memory_store().await;
        let start = datetime!(2026-12-30 02:00 UTC);
        let end = datetime!(2026-12-30 02:30 UTC);
        assert_eq!(
            store
                .record_alerts(&[alert("a1", start, None)])
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .record_alerts(&[alert("a1", start, None)])
                .await
                .unwrap(),
            0,
            "a repeat"
        );
        assert_eq!(
            store
                .record_alerts(&[alert("a1", start, Some(end))])
                .await
                .unwrap(),
            1
        );
        let later = datetime!(2026-12-30 02:45 UTC);
        assert_eq!(
            store
                .record_alerts(&[alert("a1", start, Some(later))])
                .await
                .unwrap(),
            0,
            "the first resolution stands"
        );
        let between = |since, until| store.alerts_between(since, until, &Scope::All);
        let found = between(
            datetime!(2026-12-30 02:20 UTC),
            datetime!(2026-12-30 03:00 UTC),
        )
        .await
        .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].alert, alert("a1", start, Some(end)));
        let by_id = store.alert(found[0].id).await.unwrap();
        assert_eq!(by_id.as_ref(), Some(&found[0]));
        assert_eq!(store.alert(found[0].id + 1).await.unwrap(), None);
        assert!(
            between(
                datetime!(2026-12-30 02:31 UTC),
                datetime!(2026-12-30 03:00 UTC)
            )
            .await
            .unwrap()
            .is_empty()
        );
    }

    #[tokio::test]
    async fn migration_ends_alerts_left_open_by_a_later_copy() {
        let store = memory_store().await;
        let [first, again, end] = [
            datetime!(2026-12-30 05:30 UTC),
            datetime!(2026-12-30 13:04 UTC),
            datetime!(2026-12-30 13:05 UTC),
        ];
        // Stored as before the fix: the first copy is still open.
        for (fingerprint, started, ended) in [
            ("a1", first, None),
            ("a1", again, Some(end)),
            ("other", first, None),
        ] {
            sqlx::query(
                "INSERT INTO alerts (source, fingerprint, name, summary, started_at, ended_at) \
                 VALUES ('alertmanager', $1, 'OrdersDown', 's', $2, $3)",
            )
            .bind(fingerprint)
            .bind(unix_millis(started))
            .bind(ended.map(unix_millis))
            .execute(&store.pool)
            .await
            .unwrap();
        }

        sqlx::raw_sql(include_str!(
            "../migrations/sqlite/0019_end_refired_alerts.sql"
        ))
        .execute(&store.pool)
        .await
        .unwrap();

        let mut ends: Vec<_> = store
            .alerts_between(first, end, &Scope::All)
            .await
            .unwrap()
            .into_iter()
            .map(|a| (a.alert.fingerprint, a.alert.started_at, a.alert.ended_at))
            .collect();
        ends.sort();
        assert_eq!(
            ends,
            [
                ("a1".to_owned(), first, Some(again)),
                ("a1".to_owned(), again, Some(end)),
                ("other".to_owned(), first, None),
            ]
        );
        assert_eq!(
            include_str!("../migrations/sqlite/0019_end_refired_alerts.sql"),
            include_str!("../migrations/postgres/0019_end_refired_alerts.sql"),
        );
    }

    #[tokio::test]
    async fn an_alert_no_longer_sent_ends_when_it_was_last_sent() {
        let store = memory_store().await;
        let start = datetime!(2026-12-30 05:30 UTC);
        let mut paged = alert("incident", start, None);
        paged.source = "pagerduty".into();
        store
            .record_alerts(&[alert("a1", start, None), paged])
            .await
            .unwrap();
        let sent: i64 =
            sqlx::query_scalar("SELECT last_sent_at FROM alerts WHERE fingerprint = 'a1'")
                .fetch_one(&store.pool)
                .await
                .unwrap();
        let sent = OffsetDateTime::from_unix_timestamp_nanos(i128::from(sent) * 1_000_000).unwrap();

        assert_eq!(
            store.end_silent_alerts(sent).await.unwrap(),
            0,
            "sent at the cutoff"
        );
        let later = sent + time::Duration::milliseconds(1);
        assert_eq!(
            store.end_silent_alerts(later).await.unwrap(),
            1,
            "PagerDuty sends no repeats, so it stays"
        );
        let mut ends: Vec<_> = store
            .alerts_between(start, later, &Scope::All)
            .await
            .unwrap()
            .into_iter()
            .map(|a| (a.alert.source, a.alert.ended_at))
            .collect();
        ends.sort();
        assert_eq!(
            ends,
            [
                ("alertmanager".to_owned(), Some(sent)),
                ("pagerduty".to_owned(), None)
            ]
        );
    }

    #[tokio::test]
    async fn a_repeat_counts_as_sent() {
        let store = memory_store().await;
        let start = datetime!(2026-12-30 05:30 UTC);
        store
            .record_alerts(&[alert("a1", start, None)])
            .await
            .unwrap();
        sqlx::query("UPDATE alerts SET last_sent_at = 0")
            .execute(&store.pool)
            .await
            .unwrap();

        store
            .record_alerts(&[alert("a1", start, None)])
            .await
            .unwrap();

        let cutoff = OffsetDateTime::now_utc() - time::Duration::hours(1);
        assert_eq!(store.end_silent_alerts(cutoff).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn an_alert_that_fires_again_ends_the_earlier_copy() {
        // After a restart, Prometheus fires a still-true alert again with a
        // new start, and no resolution ever comes for the first copy.
        let store = memory_store().await;
        let first = datetime!(2026-12-30 05:30 UTC);
        let again = datetime!(2026-12-30 13:04 UTC);
        let end = datetime!(2026-12-30 13:05 UTC);
        store
            .record_alerts(&[alert("a1", first, None), alert("other", first, None)])
            .await
            .unwrap();
        assert_eq!(
            store
                .record_alerts(&[alert("a1", again, Some(end))])
                .await
                .unwrap(),
            2,
            "the new copy, and the first one ending"
        );
        // A late firing message for an older copy is ended as it arrives.
        let older = datetime!(2026-12-30 04:00 UTC);
        store
            .record_alerts(&[alert("a1", older, None)])
            .await
            .unwrap();

        let found = store.alerts_between(older, end, &Scope::All).await.unwrap();
        let mut ends: Vec<_> = found
            .iter()
            .map(|a| {
                (
                    a.alert.fingerprint.as_str(),
                    a.alert.started_at,
                    a.alert.ended_at,
                )
            })
            .collect();
        ends.sort();
        assert_eq!(
            ends,
            [
                ("a1", older, Some(first)),
                ("a1", first, Some(again)),
                ("a1", again, Some(end)),
                ("other", first, None),
            ]
        );
    }

    #[tokio::test]
    async fn retention_drops_alerts_that_ended_or_started_before_the_cutoff() {
        let store = memory_store().await;
        store
            .record_alerts(&[
                alert(
                    "old",
                    datetime!(2026-12-30 00:00 UTC),
                    Some(datetime!(2026-12-30 00:10 UTC)),
                ),
                alert("stuck", datetime!(2026-12-30 00:00 UTC), None),
                alert(
                    "recent",
                    datetime!(2026-12-30 00:00 UTC),
                    Some(datetime!(2026-12-30 03:00 UTC)),
                ),
            ])
            .await
            .unwrap();
        store
            .delete_older_than(&everything_before(datetime!(2026-12-30 02:00 UTC)))
            .await
            .unwrap();
        let kept: Vec<String> = store
            .alerts_between(
                datetime!(2026-12-29 00:00 UTC),
                datetime!(2026-12-31 00:00 UTC),
                &Scope::All,
            )
            .await
            .unwrap()
            .into_iter()
            .map(|a| a.alert.fingerprint)
            .collect();
        assert_eq!(kept, ["recent"]);
    }

    #[tokio::test]
    async fn retention_keeps_each_workloads_latest_health_unless_gone() {
        let store = memory_store().await;
        let report = |workload: &str, status: &str, at| HealthReport {
            cluster: "prod".into(),
            namespace: "shop".into(),
            workload_kind: "Deployment".into(),
            workload: workload.into(),
            service: workload.into(),
            project: None,
            status: status.into(),
            text: status.into(),
            at,
        };
        store
            .record_health(&[
                report("web", "failing", datetime!(2026-12-30 00:00 UTC)),
                report("web", "healthy", datetime!(2026-12-30 01:00 UTC)),
                report("old", "gone", datetime!(2026-12-30 00:30 UTC)),
                report("api", "affected", datetime!(2026-12-30 03:00 UTC)),
            ])
            .await
            .unwrap();
        store
            .delete_older_than(&everything_before(datetime!(2026-12-30 02:00 UTC)))
            .await
            .unwrap();
        let kept: Vec<(String, String)> = store
            .health_history(
                datetime!(2026-12-30 00:00 UTC),
                datetime!(2026-12-31 00:00 UTC),
                &Scope::All,
            )
            .await
            .unwrap()
            .into_iter()
            .map(|r| (r.workload, r.status))
            .collect();
        assert_eq!(
            kept,
            [
                ("api".to_owned(), "affected".to_owned()),
                ("web".to_owned(), "healthy".to_owned()),
            ]
        );
    }

    #[tokio::test]
    async fn agents_answers_go_with_the_shortest_kept_source() {
        let store = memory_store().await;
        let read = |hour: u8| Read {
            subject: None,
            at: datetime!(2026-12-30 00:00 UTC) + time::Duration::hours(hour.into()),
            reader: "agent:holmes".into(),
            path: "/v1/changes".into(),
            status: 200,
        };
        let answer = AgentRead {
            tool: Some("list_changes".into()),
            call: Some("c1".into()),
            answer: Some("{\"changes\":[]}".into()),
            answer_bytes: 14,
        };
        for hour in [1, 3] {
            store.record_read(&read(hour), Some(&answer)).await.unwrap();
        }

        // GitLab is kept from 02:00, the audit log from 00:00.
        let cutoffs = Cutoffs {
            default: datetime!(2026-12-30 00:00 UTC),
            by_source: vec![(Source::Gitlab, datetime!(2026-12-30 02:00 UTC))],
        };
        store.delete_older_than(&cutoffs).await.unwrap();

        let reads = store
            .agent_reads(
                datetime!(2026-12-30 00:00 UTC),
                datetime!(2026-12-31 00:00 UTC),
                10,
            )
            .await
            .unwrap();
        let answers: Vec<Option<&str>> = reads.iter().map(|(_, a)| a.answer.as_deref()).collect();
        assert_eq!(
            answers,
            [Some("{\"changes\":[]}"), None],
            "the read stays, its answer goes"
        );
        assert!(reads.iter().all(|(_, a)| a.answer_bytes == 14));
    }

    #[tokio::test]
    async fn retention_deletes_old_gaps_and_agents() {
        let store = memory_store().await;
        store
            .heartbeat(
                "old",
                &AgentReport::default(),
                datetime!(2026-12-30 00:00 UTC),
            )
            .await
            .unwrap();
        store
            .heartbeat(
                "old",
                &AgentReport::default(),
                datetime!(2026-12-30 01:00 UTC),
            )
            .await
            .unwrap();
        store
            .heartbeat(
                "new",
                &AgentReport::default(),
                datetime!(2026-12-30 03:00 UTC),
            )
            .await
            .unwrap();

        store
            .delete_older_than(&everything_before(datetime!(2026-12-30 02:00 UTC)))
            .await
            .unwrap();

        let gaps = store
            .gaps(
                datetime!(2026-12-29 00:00 UTC),
                datetime!(2026-12-30 03:01 UTC),
                datetime!(2026-12-30 03:01 UTC),
            )
            .await
            .unwrap();
        assert_eq!(gaps, []);
    }

    fn by(raw_ref: &str, actor: &str) -> Attribution {
        Attribution {
            raw_ref: raw_ref.into(),
            actor: actor.into(),
            replicas: None,
        }
    }

    fn scaled_to(raw_ref: &str, replicas: i64) -> Attribution {
        Attribution {
            replicas: Some(replicas),
            ..by(raw_ref, "admin")
        }
    }

    /// A stored change that set replicas to `to`, as the agent sends one.
    fn scale_change(raw_ref: &str, to: i64) -> IncomingChange {
        let mut change = incoming(Source::Kubernetes, raw_ref, None);
        change.kind = tidemark_core::Kind::Scale;
        change.diff = Some(json!([
            {"op": "test", "path": "/replicas", "value": 1},
            {"op": "replace", "path": "/replicas", "value": to}
        ]));
        change
    }

    #[tokio::test]
    async fn scale_actor_needs_the_replica_change_it_asked_for() {
        let store = memory_store().await;
        let mut image = incoming(Source::Kubernetes, "k8s:image", None);
        image.diff = Some(json!([{"op": "replace", "path": "/template", "value": "x"}]));
        let changes = vec![
            scale_change("k8s:to-2", 2),
            scale_change("k8s:to-3", 3),
            image,
        ];
        store.ingest(changes, NOW).await.unwrap();

        let outcome = store
            .attribute(
                &Source::Kubernetes,
                vec![
                    scaled_to("k8s:to-2", 2),
                    // A no-op scale answers with the version an earlier write made.
                    scaled_to("k8s:to-3", 2),
                    scaled_to("k8s:image", 2),
                ],
                NOW,
            )
            .await
            .unwrap();

        assert_eq!(outcome.attributed, 1);
        assert_eq!(outcome.unchanged, 2);
        assert_eq!(stored_by_ref(&store, "k8s:to-2").await.actor, "admin");
        assert_eq!(stored_by_ref(&store, "k8s:to-3").await.actor, "unknown");
        assert_eq!(stored_by_ref(&store, "k8s:image").await.actor, "unknown");
    }

    #[tokio::test]
    async fn held_scale_actor_is_checked_when_its_change_arrives() {
        let store = memory_store().await;
        store
            .attribute(
                &Source::Kubernetes,
                vec![scaled_to("k8s:to-2", 2), scaled_to("k8s:to-3", 2)],
                NOW,
            )
            .await
            .unwrap();
        let changes = vec![scale_change("k8s:to-2", 2), scale_change("k8s:to-3", 3)];
        store.ingest(changes, NOW).await.unwrap();

        assert_eq!(stored_by_ref(&store, "k8s:to-2").await.actor, "admin");
        assert_eq!(stored_by_ref(&store, "k8s:to-3").await.actor, "unknown");
        assert_eq!(
            store
                .expire_pending_actors(NOW + time::Duration::days(2))
                .await
                .unwrap(),
            0,
            "a held actor is used up by its change either way"
        );
    }

    #[tokio::test]
    async fn actor_attaches_only_to_unknown_change_with_same_raw_ref() {
        let store = memory_store().await;
        let mut named = incoming(Source::Kubernetes, "k8s:named", None);
        named.actor = "dev@example.com".into();
        let gitlab = incoming(Source::Gitlab, "k8s:unknown", None);
        store
            .ingest(
                vec![
                    incoming(Source::Kubernetes, "k8s:unknown", None),
                    named,
                    gitlab,
                ],
                NOW,
            )
            .await
            .unwrap();

        let outcome = store
            .attribute(
                &Source::Kubernetes,
                vec![by("k8s:unknown", "admin"), by("k8s:named", "admin")],
                NOW,
            )
            .await
            .unwrap();

        assert_eq!(
            outcome,
            AttributeOutcome {
                attributed: 1,
                pending: 0,
                unchanged: 1
            }
        );
        assert_eq!(
            stored_by_ref(&store, "k8s:named").await.actor,
            "dev@example.com"
        );
        let actors: Vec<(String, String)> = sqlx::query_as(
            "SELECT source, actor FROM change_events WHERE raw_ref = 'k8s:unknown' ORDER BY source",
        )
        .fetch_all(&store.pool)
        .await
        .unwrap();
        assert_eq!(
            actors,
            [
                ("gitlab".to_owned(), "unknown".to_owned()),
                ("kubernetes".to_owned(), "admin".to_owned())
            ]
        );
    }

    #[tokio::test]
    async fn pending_actor_applies_on_ingest() {
        let store = memory_store().await;
        let outcome = store
            .attribute(&Source::Kubernetes, vec![by("k8s:later", "admin")], NOW)
            .await
            .unwrap();
        assert_eq!(outcome.pending, 1);

        store
            .ingest(vec![incoming(Source::Kubernetes, "k8s:later", None)], NOW)
            .await
            .unwrap();

        assert_eq!(stored_by_ref(&store, "k8s:later").await.actor, "admin");
        assert_eq!(
            store
                .expire_pending_actors(NOW + time::Duration::days(2))
                .await
                .unwrap(),
            0,
            "the applied attribution should be gone"
        );
    }

    #[tokio::test]
    async fn first_heartbeat_has_no_previous() {
        let store = memory_store().await;
        assert_eq!(
            store
                .heartbeat("prod", &AgentReport::default(), NOW)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn late_heartbeat_records_a_gap() {
        let store = memory_store().await;
        let first = datetime!(2026-12-30 02:00 UTC);
        let late = datetime!(2026-12-30 02:09 UTC);
        store
            .heartbeat("prod", &AgentReport::default(), first)
            .await
            .unwrap();

        assert_eq!(
            store
                .heartbeat("prod", &AgentReport::default(), late)
                .await
                .unwrap(),
            Some(first)
        );

        let gaps = store.gaps(first, late, late).await.unwrap();
        assert_eq!(
            gaps,
            [Gap {
                cluster: "prod".into(),
                from: first,
                to: Some(late),
            }]
        );
    }

    #[tokio::test]
    async fn prompt_heartbeat_records_no_gap() {
        let store = memory_store().await;
        let first = datetime!(2026-12-30 02:00 UTC);
        let next = datetime!(2026-12-30 02:00:30 UTC);
        store
            .heartbeat("prod", &AgentReport::default(), first)
            .await
            .unwrap();
        store
            .heartbeat("prod", &AgentReport::default(), next)
            .await
            .unwrap();

        assert_eq!(store.gaps(first, next, next).await.unwrap(), []);
    }

    #[tokio::test]
    async fn silent_cluster_shows_an_open_gap() {
        let store = memory_store().await;
        let last = datetime!(2026-12-30 02:00 UTC);
        let now = datetime!(2026-12-30 02:05 UTC);
        store
            .heartbeat("prod", &AgentReport::default(), last)
            .await
            .unwrap();
        store
            .heartbeat(
                "staging",
                &AgentReport::default(),
                datetime!(2026-12-30 02:04:30 UTC),
            )
            .await
            .unwrap();

        let gaps = store
            .gaps(datetime!(2026-12-30 01:00 UTC), now, now)
            .await
            .unwrap();
        assert_eq!(
            gaps,
            [Gap {
                cluster: "prod".into(),
                from: last,
                to: None,
            }]
        );
    }

    #[tokio::test]
    async fn concurrent_ingests_on_a_shared_database_all_succeed() {
        // A file database, or Postgres, has many connections, unlike an
        // in-memory one, so writers really race.
        let path = std::env::temp_dir().join(format!("tidemark-{}.db", Ulid::generate()));
        let store = if std::env::var_os("TIDEMARK_TEST_POSTGRES_URL").is_some() {
            memory_store().await
        } else {
            Store::connect(&format!("sqlite://{}?mode=rwc", path.display()))
                .await
                .unwrap()
        };

        let mut tasks = Vec::new();
        for i in 0..40 {
            let store = store.clone();
            // Pairs share a revision, so both racers try to start its change set.
            let change = incoming(
                Source::Kubernetes,
                &format!("k8s:{i}"),
                Some(&format!("rev-{}", i / 2)),
            );
            tasks.push(tokio::spawn(async move {
                store.ingest(vec![change], NOW).await
            }));
        }
        for task in tasks {
            task.await.unwrap().unwrap();
        }
        // The same change from two racers is stored once.
        let same = incoming(Source::Gitlab, "gl:race", None);
        let (a, b) = tokio::join!(
            store.ingest(vec![same.clone()], NOW),
            store.ingest(vec![same], NOW)
        );
        let outcomes = [a.unwrap(), b.unwrap()];
        assert_eq!(outcomes.iter().map(|o| o.accepted).sum::<usize>(), 1);

        let distinct: i64 = sqlx::query_scalar(
            "SELECT COUNT(DISTINCT change_set_id) FROM change_events WHERE revisions IS NOT NULL",
        )
        .fetch_one(&store.pool)
        .await
        .unwrap();
        assert_eq!(distinct, 20);
        drop(store);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[tokio::test]
    async fn rejects_blank_raw_ref() {
        let store = memory_store().await;
        let err = store
            .ingest(vec![incoming(Source::Kubernetes, "  ", None)], NOW)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, IngestError::Invalid(msg) if msg == "change 1: raw_ref is empty"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn blank_revision_never_joins_a_change_set() {
        let store = memory_store().await;
        store
            .ingest(
                vec![
                    incoming(Source::Kubernetes, "a", Some("")),
                    incoming(Source::Gitlab, "b", Some(" ")),
                ],
                NOW,
            )
            .await
            .unwrap();

        let ids = change_set_ids(&store).await;
        assert_ne!(ids[0].1, ids[1].1);
        assert!(stored_by_ref(&store, "a").await.revisions.is_empty());
    }

    #[tokio::test]
    async fn a_session_unused_for_an_hour_ends() {
        let store = memory_store().await;
        let idle = Duration::hours(1);
        let begun = datetime!(2026-12-31 09:00 UTC);
        let session = Session {
            subject: "ana-sub".into(),
            name: "ana@example.com".into(),
            groups: vec!["shop".into()],
        };
        for hash in ["used", "idle", "glanced"] {
            store
                .create_session(hash, &session, begun, begun + Duration::hours(12))
                .await
                .unwrap();
        }
        let read = |hash: &'static str, at: OffsetDateTime| {
            let store = store.clone();
            async move { store.session(hash, at, at - idle).await.unwrap().is_some() }
        };
        let minutes = |m: i64| begun + Duration::minutes(m);

        // Each use moves the hour along.
        assert!(read("used", minutes(59)).await);
        assert!(read("used", minutes(118)).await);
        assert!(!read("used", minutes(179)).await, "idle for 61 minutes");
        // Unused since sign-in.
        assert!(!read("idle", minutes(61)).await);
        // A use within a minute of the last isn't written, so it doesn't
        // move the hour.
        assert!(read("glanced", minutes(0) + Duration::seconds(30)).await);
        assert!(!read("glanced", minutes(61)).await);

        store
            .expire_sessions(minutes(60), minutes(0))
            .await
            .unwrap();
        let left: Vec<(String,)> = sqlx::query_as("SELECT token_hash FROM sessions")
            .fetch_all(&store.pool)
            .await
            .unwrap();
        assert_eq!(left, [("used".to_owned(),)], "the idle ones are deleted");
    }
}
