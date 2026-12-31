//! Ranking: which change sets before an alert most likely caused it. Each
//! rule from the design doc gives points, and every rule that gave points is
//! kept with the result, so anyone can check why a change ranks first.

use std::collections::BTreeMap;

use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use tidemark_core::{ChangeEvent, Kind};
use time::{Duration, OffsetDateTime};
use ulid::Ulid;

use crate::{
    services::Services,
    store::{Alert, HealthReport, MAX_HEALTH_REPORTS, Store},
    teams::Scope,
};

/// How many causes a ranking returns.
pub const TOP: usize = 10;
const MAX_WINDOW_MINUTES: u32 = 24 * 60;
const MAX_POINTS: i32 = 100;
/// How long after an alert starts a health report still says how things
/// stood when it did, since agents report a moment after pods change.
const HEALTH_GRACE: Duration = Duration::minutes(1);
/// Changes this close before the last change to the service that failed
/// first count with it, as one apply writes several objects.
const SAME_APPLY: Duration = Duration::minutes(1);

/// The rules' settings, from `--ranking-file`. Anything left out keeps its
/// default.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Rules {
    /// How far before an alert to look for changes.
    window_minutes: u32,
    /// Other windows for alerts with these names.
    alert_windows: BTreeMap<String, u32>,
    /// Minutes after which the recency points halve.
    recency_half_life_minutes: u32,
    weights: Weights,
    /// Actors that are automation, not people. `*` matches anything.
    automation_actors: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Weights {
    same_service: i32,
    depends_on: i32,
    same_scope: i32,
    failed_first: i32,
    recency: i32,
    high_risk: i32,
    person: i32,
    routine: i32,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            window_minutes: 60,
            alert_windows: BTreeMap::new(),
            recency_half_life_minutes: 15,
            weights: Weights::default(),
            automation_actors: [
                "system:*",
                "argocd",
                "flux",
                "*gitlab-ci*",
                "*pipeline*",
                "*horizontal-pod-autoscaler*",
            ]
            .map(String::from)
            .to_vec(),
        }
    }
}

impl Default for Weights {
    fn default() -> Self {
        Self {
            same_service: 50,
            depends_on: 40,
            same_scope: 10,
            failed_first: 40,
            recency: 20,
            high_risk: 15,
            person: 15,
            routine: -30,
        }
    }
}

/// One rule that gave a change set points.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reason {
    pub rule: &'static str,
    pub points: i32,
    pub text: String,
}

/// A change set that may have caused an alert.
#[derive(Debug, Clone, Serialize)]
pub struct Cause {
    pub change_set_id: Ulid,
    pub score: i32,
    /// Some of it reached Tidemark after the alert started, so an earlier
    /// ranking would have missed it.
    pub late: bool,
    pub reasons: Vec<Reason>,
    /// Its changes before the alert, oldest first.
    pub changes: Vec<ChangeEvent>,
}

impl Rules {
    pub fn load(path: &std::path::Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("could not read the ranking file {}", path.display()))?;
        Self::parse(&text)
            .with_context(|| format!("the ranking file {} is not valid", path.display()))
    }

    pub(crate) fn parse(text: &str) -> anyhow::Result<Self> {
        let rules: Self = serde_norway::from_str(text)?;
        for minutes in std::iter::once(&rules.window_minutes).chain(rules.alert_windows.values()) {
            ensure!(
                (1..=MAX_WINDOW_MINUTES).contains(minutes),
                "a window must be 1 to {MAX_WINDOW_MINUTES} minutes"
            );
        }
        ensure!(
            rules.recency_half_life_minutes >= 1,
            "recency_half_life_minutes must be at least 1"
        );
        let w = &rules.weights;
        for points in [
            w.same_service,
            w.depends_on,
            w.same_scope,
            w.failed_first,
            w.recency,
            w.high_risk,
            w.person,
            w.routine,
        ] {
            ensure!(
                (-MAX_POINTS..=MAX_POINTS).contains(&points),
                "a weight must be -{MAX_POINTS} to {MAX_POINTS}"
            );
        }
        Ok(rules)
    }

    /// The changes a ranking for `alert` reads: from the window's start up
    /// to, not including, the alert's start.
    pub fn window(&self, alert: &Alert) -> (OffsetDateTime, OffsetDateTime) {
        let minutes = self
            .alert_windows
            .get(&alert.name)
            .copied()
            .unwrap_or(self.window_minutes);
        (
            alert.started_at - Duration::minutes(minutes.into()),
            alert.started_at,
        )
    }

    /// Ranks the change sets before `alert` that `scope` may see, reading
    /// the agents' health reports for which service failed first.
    pub async fn rank_stored(
        &self,
        store: &Store,
        alert: &Alert,
        scope: &Scope,
        services: &Services,
    ) -> anyhow::Result<Vec<Cause>> {
        let (since, until) = self.window(alert);
        let changes = store.changes_between(since, until, scope).await?;
        let mut health = store
            .health_history(since, until + HEALTH_GRACE, scope)
            .await?;
        // Cut short, the reports could name the wrong service as the first
        // to fail, so the rule sits out instead.
        if health.len() > MAX_HEALTH_REPORTS {
            health.clear();
        }
        Ok(self.rank(alert, changes, services, &health))
    }

    /// The change sets in `changes` that fall in the alert's window, best
    /// first, at most [`TOP`]. `health` is the agents' reports over the
    /// window, by workload and then time.
    pub fn rank(
        &self,
        alert: &Alert,
        changes: Vec<ChangeEvent>,
        services: &Services,
        health: &[HealthReport],
    ) -> Vec<Cause> {
        let (since, until) = self.window(alert);
        let mut sets = BTreeMap::<Ulid, Vec<ChangeEvent>>::new();
        for change in changes {
            if change.occurred_at >= since && change.occurred_at < until {
                sets.entry(change.change_set_id).or_default().push(change);
            }
        }
        let first = failed_first(alert, health, services)
            .and_then(|(service, since)| last_changes_to(&service, since, alert, &sets, services));
        let mut causes: Vec<Cause> = sets
            .into_iter()
            .map(|(change_set_id, mut changes)| {
                changes.sort_by_key(|change| change.occurred_at);
                let first = first
                    .as_ref()
                    .and_then(|(ids, text)| ids.contains(&change_set_id).then_some(text.as_str()));
                let reasons = self.reasons(alert, &changes, services, first);
                Cause {
                    change_set_id,
                    score: reasons.iter().map(|reason| reason.points).sum(),
                    late: changes
                        .iter()
                        .any(|change| change.observed_at > alert.started_at),
                    reasons,
                    changes,
                }
            })
            .collect();
        causes.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| latest(b).cmp(&latest(a)))
        });
        causes.truncate(TOP);
        causes
    }

    /// The rules a change set meets. It meets a rule when any of its changes
    /// does, except the routine rule, which needs every change to be routine.
    fn reasons(
        &self,
        alert: &Alert,
        changes: &[ChangeEvent],
        services: &Services,
        failed_first: Option<&str>,
    ) -> Vec<Reason> {
        let w = &self.weights;
        let mut reasons = Vec::new();
        let mut give = |rule, points, text: String| {
            if points != 0 {
                reasons.push(Reason { rule, points, text });
            }
        };
        let names: Vec<&str> = changes
            .iter()
            .flat_map(|change| [services.service_of(change), change.target.name.as_deref()])
            .flatten()
            .collect();
        if let Some(alerting) = alert.service.as_deref() {
            if names.contains(&alerting) {
                give(
                    "same_service",
                    w.same_service,
                    format!("Changed {alerting}, the service that alerted"),
                );
            } else if let Some(path) = names
                .iter()
                .filter_map(|name| services.dependency_path(alerting, name))
                .min_by_key(Vec::len)
            {
                give("depends_on", w.depends_on, depends_text(alerting, &path));
            }
        }
        if let Some(text) = same_scope(alert, changes) {
            give("same_scope", w.same_scope, text);
        }
        if let Some(text) = failed_first {
            give("failed_first", w.failed_first, text.to_owned());
        }
        if let Some(last) = changes.last() {
            let minutes = (alert.started_at - last.occurred_at).as_seconds_f64() / 60.0;
            let decay = 0.5_f64.powf(minutes / f64::from(self.recency_half_life_minutes));
            // A weight of at most 100 times a factor of at most 1 fits.
            #[allow(clippy::cast_possible_truncation)]
            let points = (f64::from(w.recency) * decay).round() as i32;
            give("recency", points, before_text(minutes));
        }
        if let Some(kind) = changes.iter().find_map(|change| high_risk(change.kind)) {
            give("high_risk", w.high_risk, kind.to_owned());
        }
        if let Some(person) = changes.iter().find(|change| self.is_person(&change.actor)) {
            give(
                "person",
                w.person,
                format!("Made by {}, not by automation", person.actor),
            );
        }
        let routine: Option<Vec<&str>> = changes.iter().map(routine).collect();
        if let Some(mut what) = routine {
            what.dedup();
            give(
                "routine",
                w.routine,
                format!("Routine: {}", what.join(", ")),
            );
        }
        reasons
    }

    /// Whether an actor is a person. `unknown` isn't, because nothing says
    /// who it was.
    fn is_person(&self, actor: &str) -> bool {
        actor != "unknown"
            && !self
                .automation_actors
                .iter()
                .any(|pattern| matches_glob(pattern, actor))
    }
}

/// Of the alerting service and everything it depends on, the one that was
/// first to go unhealthy and still was when the alert started, with when.
/// Only reports from the alert's cluster count, when it names one.
fn failed_first(
    alert: &Alert,
    health: &[HealthReport],
    services: &Services,
) -> Option<(String, OffsetDateTime)> {
    let alerting = alert.service.as_deref()?;
    let cutoff = alert.started_at + HEALTH_GRACE;
    let unhealthy = |r: &HealthReport| matches!(r.status.as_str(), "affected" | "failing");
    let mut first: Option<(String, OffsetDateTime)> = None;
    for reports in health
        .iter()
        .filter(|r| r.at <= cutoff)
        .filter(|r| alert.cluster.as_ref().is_none_or(|c| *c == r.cluster))
        .collect::<Vec<_>>()
        .chunk_by(|a, b| {
            (&a.cluster, &a.namespace, &a.workload_kind, &a.workload)
                == (&b.cluster, &b.namespace, &b.workload_kind, &b.workload)
        })
    {
        let service = reports[0].service.as_str();
        if service != alerting && services.dependency_path(alerting, service).is_none() {
            continue;
        }
        if !reports.last().is_some_and(|r| unhealthy(r)) {
            continue;
        }
        // The last report is unhealthy, so one follows any healthy report.
        let start = reports
            .iter()
            .rposition(|r| !unhealthy(r))
            .map_or(reports[0].at, |healthy| reports[healthy + 1].at);
        if first.as_ref().is_none_or(|(_, at)| start < *at) {
            first = Some((service.to_owned(), start));
        }
    }
    first
}

/// The change sets holding the last change to `service` before it went
/// unhealthy at `since`, with what to say of them. A change in another
/// cluster than the alert's doesn't count; one with no cluster does.
fn last_changes_to(
    service: &str,
    since: OffsetDateTime,
    alert: &Alert,
    sets: &BTreeMap<Ulid, Vec<ChangeEvent>>,
    services: &Services,
) -> Option<(Vec<Ulid>, String)> {
    let changed = |change: &ChangeEvent| {
        change.occurred_at <= since
            && alert
                .cluster
                .as_ref()
                .is_none_or(|cluster| change.target.cluster.as_ref().is_none_or(|c| c == cluster))
            && (services.service_of(change) == Some(service)
                || change.target.name.as_deref() == Some(service))
    };
    let last = sets
        .values()
        .flatten()
        .filter(|c| changed(c))
        .map(|c| c.occurred_at)
        .max()?;
    let ids = sets
        .iter()
        .filter(|(_, changes)| {
            changes
                .iter()
                .any(|c| changed(c) && c.occurred_at >= last - SAME_APPLY)
        })
        .map(|(id, _)| *id)
        .collect();
    let text = format!(
        "{service} was the first to go unhealthy, {} after this change",
        after_text(since - last)
    );
    Some((ids, text))
}

fn after_text(gap: Duration) -> String {
    let seconds = gap.whole_seconds().max(0);
    match seconds {
        0 => "right".to_owned(),
        1 => "1 second".to_owned(),
        2..60 => format!("{seconds} seconds"),
        60..120 => "1 minute".to_owned(),
        _ => format!("{} minutes", seconds / 60),
    }
}

fn latest(cause: &Cause) -> Option<OffsetDateTime> {
    cause.changes.last().map(|change| change.occurred_at)
}

fn depends_text(alerting: &str, path: &[String]) -> String {
    match path {
        [only] => format!("{alerting} depends on {only}"),
        [through @ .., last] => format!(
            "{alerting} depends on {last} through {}",
            through.join(", ")
        ),
        [] => format!("{alerting} depends on it"),
    }
}

fn before_text(minutes: f64) -> String {
    if minutes < 1.0 {
        "Less than a minute before the alert".to_owned()
    } else {
        // At most a day of minutes.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let whole = minutes.floor() as u32;
        if whole == 1 {
            "1 minute before the alert".to_owned()
        } else {
            format!("{whole} minutes before the alert")
        }
    }
}

/// The closest place a change shares with the alert: its namespace, else its
/// cluster, else its AWS account.
fn same_scope(alert: &Alert, changes: &[ChangeEvent]) -> Option<String> {
    let same = |ours: &Option<String>, theirs: &Option<String>| {
        ours.is_some() && ours.as_deref() == theirs.as_deref()
    };
    let target = |change: &ChangeEvent| change.target.clone();
    if let Some(t) = changes
        .iter()
        .map(target)
        .find(|t| same(&alert.cluster, &t.cluster) && same(&alert.namespace, &t.namespace))
    {
        return Some(format!(
            "In {} on {}, as the alert is",
            t.namespace.unwrap_or_default(),
            t.cluster.unwrap_or_default()
        ));
    }
    if let Some(t) = changes
        .iter()
        .map(target)
        .find(|t| same(&alert.cluster, &t.cluster))
    {
        return Some(format!(
            "On {}, as the alert is",
            t.cluster.unwrap_or_default()
        ));
    }
    changes
        .iter()
        .map(target)
        .find(|t| same(&alert.aws_account, &t.aws_account))
        .map(|t| {
            format!(
                "In AWS account {}, as the alert is",
                t.aws_account.unwrap_or_default()
            )
        })
}

fn high_risk(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::Iam => Some("An IAM change"),
        Kind::Network => Some("A network change"),
        Kind::Config => Some("A config change"),
        Kind::Infra => Some("An infrastructure change"),
        Kind::Deploy | Kind::Scale | Kind::Secret => None,
    }
}

/// What makes a change routine, if it is: autoscaling, or a Node coming and
/// going.
fn routine(change: &ChangeEvent) -> Option<&'static str> {
    if change.target.resource_type.as_deref() == Some("Node") {
        Some("Node churn")
    } else if change.kind == Kind::Scale && change.actor.contains("horizontal-pod-autoscaler") {
        Some("autoscaling")
    } else {
        None
    }
}

/// Whether `text` matches `pattern`, where `*` stands for any run of
/// characters.
fn matches_glob(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

#[cfg(test)]
mod cases;

#[cfg(test)]
mod tests {
    use tidemark_core::Redactor;
    use time::macros::datetime;

    use super::*;
    use crate::{demo, store::tests::memory_store, teams::Scope};

    #[test]
    fn globs_match_like_shells() {
        assert!(matches_glob(
            "system:*",
            "system:serviceaccount:kube-system:x"
        ));
        assert!(matches_glob("argocd", "argocd"));
        assert!(!matches_glob("argocd", "argocd-x"));
        assert!(matches_glob(
            "*pipeline*",
            "arn:aws:sts::1:assumed-role/ci/pipeline-9"
        ));
        assert!(matches_glob("*-ci", "terraform-ci"));
        assert!(!matches_glob("*-ci", "ci"));
        assert!(matches_glob("a*b*c", "aXbYc"));
        assert!(!matches_glob("a*b*c", "aXcYb"));
    }

    #[test]
    fn a_ranking_file_overrides_some_settings_and_refuses_mistakes() {
        let rules = Rules::parse(
            "window_minutes: 30\nalert_windows: {SlowBurn: 240}\nweights: {person: 25}\n",
        )
        .unwrap();
        assert_eq!(rules.window_minutes, 30);
        assert_eq!(rules.weights.person, 25);
        assert_eq!(rules.weights.depends_on, 40, "the rest keep their defaults");
        for (text, why) in [
            ("window_minutes: 0\n", "1 to 1440"),
            ("alert_windows: {A: 2000}\n", "1 to 1440"),
            ("weights: {person: 500}\n", "-100 to 100"),
            ("recency_half_life_minutes: 0\n", "at least 1"),
            ("weights: {persons: 5}\n", "unknown field"),
        ] {
            let err = format!("{:#}", Rules::parse(text).unwrap_err());
            assert!(err.contains(why), "{text}: {err}");
        }
    }

    #[test]
    fn the_example_file_holds_the_defaults() {
        let example = Rules::parse(include_str!("../../../deploy/ranking.example.yaml")).unwrap();
        let defaults = Rules::default();
        assert_eq!(example.window_minutes, defaults.window_minutes);
        assert_eq!(
            example.recency_half_life_minutes,
            defaults.recency_half_life_minutes
        );
        assert_eq!(example.automation_actors, defaults.automation_actors);
        assert_eq!(
            format!("{:?}", example.weights),
            format!("{:?}", defaults.weights)
        );
        assert!(example.alert_windows.is_empty());
    }

    #[test]
    fn the_first_to_fail_is_still_unhealthy_and_in_the_alerts_cluster() {
        let services = Services::parse(
            "services:\n  checkout: {depends_on: [payments, mailer]}\n  payments: {depends_on: [orders-db]}\n",
        )
        .unwrap();
        let report = |cluster: &str, workload: &str, status: &str, minute: u8| HealthReport {
            cluster: cluster.to_owned(),
            namespace: "shop".to_owned(),
            workload_kind: "Deployment".to_owned(),
            workload: workload.to_owned(),
            service: workload.to_owned(),
            project: None,
            status: status.to_owned(),
            text: String::new(),
            at: datetime!(2026-12-31 19:00 UTC) + Duration::minutes(minute.into()),
        };
        let alert = Alert {
            source: "alertmanager".to_owned(),
            fingerprint: "x".to_owned(),
            name: "CheckoutDown".to_owned(),
            summary: String::new(),
            severity: None,
            cluster: Some("prod".to_owned()),
            namespace: Some("shop".to_owned()),
            service: Some("checkout".to_owned()),
            aws_account: None,
            url: None,
            started_at: datetime!(2026-12-31 19:30 UTC),
            ended_at: None,
        };
        // Sorted by workload, then time, as the store returns them.
        let health = [
            report("prod", "checkout", "failing", 29),
            report("prod", "mailer", "failing", 5),
            report("prod", "mailer", "healthy", 6),
            report("prod", "payments", "healthy", 1),
            report("prod", "payments", "affected", 27),
            report("prod", "payments", "failing", 28),
            report("staging", "orders-db", "failing", 20),
        ];
        assert_eq!(
            failed_first(&alert, &health, &services),
            Some(("payments".to_owned(), datetime!(2026-12-31 19:27 UTC))),
            "mailer recovered and staging is another cluster"
        );
        let anywhere = Alert {
            cluster: None,
            ..alert
        };
        assert_eq!(
            failed_first(&anywhere, &health, &services).map(|(service, _)| service),
            Some("orders-db".to_owned()),
            "an alert without a cluster reads every cluster"
        );
        assert_eq!(after_text(Duration::seconds(5)), "5 seconds");
        assert_eq!(after_text(Duration::seconds(150)), "2 minutes");
    }

    /// The demo incident, ranked as the server ranks it.
    async fn demo_causes() -> Vec<Cause> {
        let now = datetime!(2027-01-05 14:00 UTC);
        let store = memory_store().await;
        demo::load_changes(&store, &Redactor::builtin(), now)
            .await
            .unwrap();
        let replay = demo::replay(now).unwrap();
        let alert = demo::alert(&replay).unwrap();
        let services = demo::services(&replay);
        Rules::default()
            .rank_stored(&store, &alert, &Scope::All, &services)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn the_demo_ranks_the_security_group_edit_first() {
        let causes = demo_causes().await;
        let summaries: Vec<&str> = causes
            .iter()
            .map(|cause| cause.changes[0].summary.as_str())
            .collect();
        assert!(
            summaries[0].starts_with("RevokeSecurityGroupIngress on orders-db-sg"),
            "{summaries:#?}"
        );
        let first: Vec<&str> = causes[0].reasons.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(
            first,
            [
                "checkout depends on orders-db",
                "5 minutes before the alert",
                "A network change",
                "Made by arn:aws:sts::111122223333:assumed-role/platform-admin/console, not by automation",
            ]
        );
        assert!(
            causes[0].late,
            "CloudTrail delivered it after the alert started"
        );
        assert!(
            summaries[1].starts_with("payments 1.43 merged"),
            "the payments release, which checkout also depends on, is next: {summaries:#?}"
        );
        assert!(
            summaries
                .iter()
                .all(|s| !s.starts_with("AuthorizeSecurityGroupIngress")),
            "the fix came after the alert"
        );
        let hpa = causes
            .iter()
            .find(|cause| cause.changes[0].summary.starts_with("HPA web"))
            .unwrap();
        assert!(hpa.reasons.iter().any(|r| r.text == "Routine: autoscaling"));
        assert_eq!(
            causes.last().unwrap().changes[0].summary,
            hpa.changes[0].summary
        );
    }
}
