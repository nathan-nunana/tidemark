//! Workload health: whether each `Deployment`, `StatefulSet` and `DaemonSet` has
//! the pods it wants ready and updated, with a Warning Event as the reason.
//!
//! The workload watchers report ready and desired counts, and a watcher on
//! Warning Events reports why pods fail. Only changes of status or text are
//! sent, so the server stores transitions.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex, PoisonError},
};

use futures_util::StreamExt;
use k8s_openapi::api::core::v1::Event;
use kube::{
    Api, Client, ResourceExt,
    runtime::{WatchStreamExt, watcher},
};
use serde::Serialize;
use tidemark_core::Redactor;
use time::{Duration, OffsetDateTime};

use crate::{object::Watched, push::Buffer};

/// A Warning Event explains a workload's state for this long after it.
const WARNING_FRESH: Duration = Duration::minutes(10);
/// Longest Event message a health text quotes.
const MESSAGE_CHARS: usize = 200;
/// Most warnings held for workloads not seen yet.
const PENDING_WARNINGS: usize = 1000;
/// The label a workload's service is read from, as for changes.
const SERVICE_LABEL: &str = "app.kubernetes.io/name";
/// The label naming the app a workload is part of, which groups the map.
const PROJECT_LABEL: &str = "app.kubernetes.io/part-of";

/// Pods a workload wants, how many of them are ready, how many run its
/// current spec, and how many it has, old ones included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Readiness {
    pub ready: i32,
    pub desired: i32,
    pub updated: i32,
    pub pods: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Healthy,
    /// Some pods it wants are not ready, or a rollout is stuck while the
    /// old pods still serve.
    Affected,
    /// None of the pods it wants are ready.
    Failing,
    /// The workload was deleted.
    Gone,
}

/// A workload's health from `at` until the next report for it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HealthReport {
    pub cluster: String,
    pub namespace: String,
    pub workload_kind: String,
    pub workload: String,
    pub service: String,
    /// The app the workload is part of, from its `app.kubernetes.io/part-of` label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub status: Status,
    pub text: String,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    namespace: String,
    kind: String,
    name: String,
}

/// A Warning Event about something no known workload owns yet.
#[derive(Debug)]
struct Pending {
    namespace: String,
    kind: String,
    name: String,
    text: String,
    at: OffsetDateTime,
}

#[derive(Debug)]
struct Workload {
    service: String,
    project: Option<String>,
    readiness: Readiness,
    warning: Option<(String, OffsetDateTime)>,
    reported: Option<(Status, String)>,
}

/// What is known of every workload's health, and what was last reported.
#[derive(Debug)]
pub struct Board {
    cluster: Arc<str>,
    workloads: HashMap<Key, Workload>,
    /// Workloads seen by a list in progress, by kind.
    listing: HashMap<String, HashSet<Key>>,
    /// Fresh warnings that matched no workload. The Event and workload lists
    /// race when the agent starts, so a warning can arrive before its owner.
    pending: Vec<Pending>,
}

impl Board {
    pub fn new(cluster: Arc<str>) -> Self {
        Self {
            cluster,
            workloads: HashMap::new(),
            listing: HashMap::new(),
            pending: Vec::new(),
        }
    }

    /// Records a workload's counts, and returns a report if its health moved.
    pub fn workload(
        &mut self,
        kind: &str,
        namespace: &str,
        name: &str,
        (service, project): (String, Option<String>),
        readiness: Readiness,
        now: OffsetDateTime,
    ) -> Option<HealthReport> {
        let key = Key {
            namespace: namespace.to_owned(),
            kind: kind.to_owned(),
            name: name.to_owned(),
        };
        if let Some(seen) = self.listing.get_mut(kind) {
            seen.insert(key.clone());
        }
        let new = !self.workloads.contains_key(&key);
        let workload = self.workloads.entry(key.clone()).or_insert(Workload {
            service: service.clone(),
            project: project.clone(),
            readiness,
            warning: None,
            reported: None,
        });
        workload.service = service;
        workload.project = project;
        workload.readiness = readiness;
        if new {
            self.claim_pending(&key, now);
        }
        self.evaluate(&key, now)
    }

    /// Reports a deleted workload as gone.
    pub fn deleted(
        &mut self,
        kind: &str,
        namespace: &str,
        name: &str,
        now: OffsetDateTime,
    ) -> Option<HealthReport> {
        let key = Key {
            namespace: namespace.to_owned(),
            kind: kind.to_owned(),
            name: name.to_owned(),
        };
        self.gone(&key, now)
    }

    /// A list of `kind` started: workloads it doesn't find were deleted.
    pub fn begin_list(&mut self, kind: &str) {
        self.listing.insert(kind.to_owned(), HashSet::new());
    }

    /// A list of `kind` finished: reports the workloads it didn't find.
    pub fn end_list(&mut self, kind: &str, now: OffsetDateTime) -> Vec<HealthReport> {
        let Some(seen) = self.listing.remove(kind) else {
            return Vec::new();
        };
        let missing: Vec<Key> = self
            .workloads
            .keys()
            .filter(|key| key.kind == kind && !seen.contains(key))
            .cloned()
            .collect();
        missing
            .iter()
            .filter_map(|key| self.gone(key, now))
            .collect()
    }

    /// Records a Warning Event about a workload or one of its pods, and
    /// returns a report if the workload's health moved.
    ///
    /// While a workload stays unhealthy, the warning that first explained it
    /// stays its reason and later ones only keep it fresh. Repeats name other
    /// pods and addresses, and would otherwise rewrite the text every few
    /// seconds.
    pub fn warning(
        &mut self,
        namespace: &str,
        involved_kind: &str,
        involved_name: &str,
        text: String,
        at: OffsetDateTime,
        now: OffsetDateTime,
    ) -> Option<HealthReport> {
        // An Event dated ahead of the clock would otherwise stay fresh.
        let at = at.min(now);
        if now - at > WARNING_FRESH {
            return None;
        }
        let Some(key) = self.owner(namespace, involved_kind, involved_name) else {
            self.pending.retain(|p| now - p.at <= WARNING_FRESH);
            if self.pending.len() < PENDING_WARNINGS {
                self.pending.push(Pending {
                    namespace: namespace.to_owned(),
                    kind: involved_kind.to_owned(),
                    name: involved_name.to_owned(),
                    text,
                    at,
                });
            }
            return None;
        };
        self.note_warning(&key, text, at, now);
        self.evaluate(&key, now)
    }

    /// Gives a new workload the held warnings it owns.
    fn claim_pending(&mut self, key: &Key, now: OffsetDateTime) {
        let pending = std::mem::take(&mut self.pending);
        for p in pending {
            if now - p.at > WARNING_FRESH {
                continue;
            }
            let candidate = p.namespace == key.namespace && p.name.starts_with(key.name.as_str());
            if candidate && self.owner(&p.namespace, &p.kind, &p.name).as_ref() == Some(key) {
                self.note_warning(key, p.text, p.at, now);
            } else {
                self.pending.push(p);
            }
        }
    }

    /// Keeps a warning as the workload's reason, unless an earlier one
    /// already explains its current trouble; then it only keeps that fresh.
    fn note_warning(&mut self, key: &Key, text: String, at: OffsetDateTime, now: OffsetDateTime) {
        let Some(workload) = self.workloads.get_mut(key) else {
            return;
        };
        let healthy = workload
            .reported
            .as_ref()
            .is_none_or(|(status, _)| *status == Status::Healthy);
        match &mut workload.warning {
            Some((_, seen)) if *seen > at => {}
            Some((_, seen)) if !healthy && now - *seen <= WARNING_FRESH => *seen = at,
            warning => *warning = Some((text, at)),
        }
    }

    fn gone(&mut self, key: &Key, now: OffsetDateTime) -> Option<HealthReport> {
        let workload = self.workloads.remove(key)?;
        workload.reported.as_ref()?;
        Some(self.report(
            key,
            (workload.service, workload.project),
            Status::Gone,
            "Deleted".to_owned(),
            now,
        ))
    }

    /// The workload an Event is about. Pods and `ReplicaSets` are matched to
    /// their workload by the names Kubernetes controllers give them, because
    /// the agent can't read Pods to follow their owners.
    fn owner(&self, namespace: &str, kind: &str, name: &str) -> Option<Key> {
        self.workloads
            .keys()
            .filter(|key| key.namespace == namespace)
            .filter(|key| match kind {
                "Pod" => name
                    .strip_prefix(key.name.as_str())
                    .and_then(|rest| rest.strip_prefix('-'))
                    .is_some_and(|suffix| pod_suffix_fits(&key.kind, suffix)),
                "ReplicaSet" => {
                    key.kind == "Deployment"
                        && name
                            .strip_prefix(key.name.as_str())
                            .and_then(|rest| rest.strip_prefix('-'))
                            .is_some_and(is_hash)
                }
                _ => key.kind == kind && key.name == name,
            })
            .max_by_key(|key| key.name.len())
            .cloned()
    }

    fn evaluate(&mut self, key: &Key, now: OffsetDateTime) -> Option<HealthReport> {
        let workload = self.workloads.get(key)?;
        let Readiness {
            ready,
            desired,
            updated,
            pods,
        } = workload.readiness;
        let warning = workload
            .warning
            .as_ref()
            .filter(|(_, at)| now - *at <= WARNING_FRESH)
            .map(|(text, _)| text);
        // Old pods serving while new ones fail is a stuck rollout, not health.
        // A rollout is under way while fewer pods than wanted run the new
        // spec, or old pods remain: with one replica the new pod counts as
        // updated as soon as it exists, ready or not.
        let old = (pods - updated).max(0);
        let stuck = (updated < desired || old > 0) && warning.is_some();
        let status = if desired <= 0 || (ready >= desired && !stuck) {
            Status::Healthy
        } else if ready <= 0 {
            Status::Failing
        } else {
            Status::Affected
        };
        let mut text = if desired <= 0 {
            "Scaled to zero".to_owned()
        } else {
            format!("{} of {desired} ready", ready.clamp(0, desired))
        };
        if status != Status::Healthy {
            if stuck && updated < desired {
                text = format!("{text}, {} of {desired} updated", updated.max(0));
            } else if stuck {
                let pods = if old == 1 { "pod" } else { "pods" };
                text = format!("{text}, {old} old {pods} still serving");
            }
            if let Some(warning) = warning {
                text = format!("{text}: {warning}");
            }
        }
        let moved = workload
            .reported
            .as_ref()
            .is_none_or(|(s, t)| *s != status || *t != text);
        if !moved {
            return None;
        }
        let names = (workload.service.clone(), workload.project.clone());
        if let Some(workload) = self.workloads.get_mut(key) {
            workload.reported = Some((status, text.clone()));
        }
        Some(self.report(key, names, status, text, now))
    }

    fn report(
        &self,
        key: &Key,
        (service, project): (String, Option<String>),
        status: Status,
        text: String,
        now: OffsetDateTime,
    ) -> HealthReport {
        HealthReport {
            cluster: self.cluster.to_string(),
            namespace: key.namespace.clone(),
            workload_kind: key.kind.clone(),
            workload: key.name.clone(),
            service,
            project,
            status,
            text,
            at: now,
        }
    }
}

/// Whether `suffix` is what a controller appends to a workload's name to
/// name one of its pods.
fn pod_suffix_fits(kind: &str, suffix: &str) -> bool {
    match kind {
        // <template hash>-<5 characters>
        "Deployment" => suffix
            .rsplit_once('-')
            .is_some_and(|(hash, id)| is_hash(hash) && is_pod_id(id)),
        "StatefulSet" => !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()),
        "DaemonSet" => is_pod_id(suffix),
        _ => false,
    }
}

fn is_hash(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn is_pod_id(s: &str) -> bool {
    s.len() == 5 && is_hash(s)
}

/// The board and where its reports go, shared by every watcher.
#[derive(Debug, Clone)]
pub struct Health {
    board: Arc<Mutex<Board>>,
    reports: Buffer<HealthReport>,
}

impl Health {
    pub fn new(cluster: Arc<str>, reports: Buffer<HealthReport>) -> Self {
        Self {
            board: Arc::new(Mutex::new(Board::new(cluster))),
            reports,
        }
    }

    fn with_board<T>(&self, f: impl FnOnce(&mut Board) -> T) -> T {
        f(&mut self.board.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn send(&self, reports: impl IntoIterator<Item = HealthReport>) {
        for report in reports {
            tracing::debug!(workload = report.workload, status = ?report.status, report.text, "health");
            self.reports.push(report);
        }
    }

    /// Takes the counts from a workload watcher's event. Other types have
    /// no readiness and are ignored.
    pub fn observe<K: Watched>(&self, event: &watcher::Event<K>, now: OffsetDateTime) {
        let kind = K::kind(&());
        let reports = self.with_board(|board| match event {
            watcher::Event::Init => {
                board.begin_list(&kind);
                Vec::new()
            }
            watcher::Event::InitDone => board.end_list(&kind, now),
            watcher::Event::InitApply(object) | watcher::Event::Apply(object) => object
                .readiness()
                .and_then(|readiness| {
                    let name = object.name_any();
                    let labels = object.labels();
                    let service = labels
                        .get(SERVICE_LABEL)
                        .cloned()
                        .unwrap_or_else(|| name.clone());
                    let project = labels.get(PROJECT_LABEL).cloned();
                    board.workload(
                        &kind,
                        &object.namespace().unwrap_or_default(),
                        &name,
                        (service, project),
                        readiness,
                        now,
                    )
                })
                .into_iter()
                .collect(),
            watcher::Event::Delete(object) => object
                .readiness()
                .and_then(|_| {
                    board.deleted(
                        &kind,
                        &object.namespace().unwrap_or_default(),
                        &object.name_any(),
                        now,
                    )
                })
                .into_iter()
                .collect(),
        });
        self.send(reports);
    }

    fn warning(&self, event: &Event, now: OffsetDateTime) {
        let involved = &event.involved_object;
        let (Some(kind), Some(name)) = (&involved.kind, &involved.name) else {
            return;
        };
        let Some(at) = warning_time(event) else {
            return;
        };
        let reason = event.reason.as_deref().unwrap_or("Warning");
        let message = warning_message(event.message.as_deref().unwrap_or_default());
        let text = if message.is_empty() {
            reason.to_owned()
        } else {
            format!("{reason}: {message}")
        };
        let namespace = involved
            .namespace
            .clone()
            .or_else(|| event.namespace())
            .unwrap_or_default();
        let report = self.with_board(|board| board.warning(&namespace, kind, name, text, at, now));
        self.send(report);
    }
}

/// An Event's message, masked whole and then cut, so a cut can't split a
/// credential into a part the masks no longer recognise.
fn warning_message(message: &str) -> String {
    static REDACTOR: LazyLock<Redactor> = LazyLock::new(Redactor::builtin);
    REDACTOR
        .redact_str(message.trim())
        .chars()
        .take(MESSAGE_CHARS)
        .collect()
}

/// When a Warning Event last happened.
fn warning_time(event: &Event) -> Option<OffsetDateTime> {
    let time = event
        .last_timestamp
        .as_ref()
        .map(|t| t.0)
        .or_else(|| event.event_time.as_ref().map(|t| t.0))
        .or_else(|| event.first_timestamp.as_ref().map(|t| t.0))?;
    OffsetDateTime::from_unix_timestamp_nanos(time.as_nanosecond()).ok()
}

/// Watches Warning Events in every namespace and gives them to `health`.
pub async fn watch_warnings(client: Client, health: Health) {
    let config = watcher::Config::default().fields("type=Warning");
    let mut events = watcher(Api::<Event>::all(client), config)
        .default_backoff()
        .applied_objects()
        .boxed();
    while let Some(event) = events.next().await {
        match event {
            Ok(event) => health.warning(&event, OffsetDateTime::now_utc()),
            Err(err) => tracing::warn!(error = %err, "watching Events failed; retrying"),
        }
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    const NOW: OffsetDateTime = datetime!(2026-12-30 12:00 UTC);

    fn board() -> Board {
        Board::new("prod".into())
    }

    fn counts(ready: i32, desired: i32) -> Readiness {
        Readiness {
            ready,
            desired,
            updated: desired,
            pods: desired,
        }
    }

    fn summary(report: Option<HealthReport>) -> Option<(Status, String)> {
        report.map(|r| (r.status, r.text))
    }

    #[test]
    fn readiness_decides_status_and_only_moves_are_reported() {
        let mut b = board();
        let mut set = |ready, desired| {
            summary(b.workload(
                "Deployment",
                "shop",
                "checkout",
                ("checkout".into(), None),
                counts(ready, desired),
                NOW,
            ))
        };
        assert_eq!(set(3, 3), Some((Status::Healthy, "3 of 3 ready".into())));
        assert_eq!(set(3, 3), None);
        assert_eq!(set(2, 3), Some((Status::Affected, "2 of 3 ready".into())));
        assert_eq!(set(0, 3), Some((Status::Failing, "0 of 3 ready".into())));
        assert_eq!(set(0, 0), Some((Status::Healthy, "Scaled to zero".into())));
    }

    #[test]
    fn a_report_names_the_app_its_workload_is_part_of() {
        let mut b = board();
        let report = b
            .workload(
                "Deployment",
                "shop",
                "checkout",
                ("checkout".into(), Some("shop".into())),
                counts(3, 3),
                NOW,
            )
            .unwrap();
        assert_eq!(report.project.as_deref(), Some("shop"));
        assert_eq!(serde_json::to_value(&report).unwrap()["project"], "shop");
        let gone = b.deleted("Deployment", "shop", "checkout", NOW).unwrap();
        assert_eq!(gone.project.as_deref(), Some("shop"));
    }

    #[test]
    fn a_pod_warning_explains_its_deployment() {
        let mut b = board();
        b.workload(
            "Deployment",
            "shop",
            "checkout",
            ("checkout".into(), None),
            counts(0, 2),
            NOW,
        );
        b.workload(
            "Deployment",
            "shop",
            "checkout-worker",
            ("worker".into(), None),
            counts(1, 1),
            NOW,
        );
        let report = b
            .warning(
                "shop",
                "Pod",
                "checkout-7d4b9c8f6-x2k9p",
                "BackOff: Back-off restarting failed container".into(),
                NOW,
                NOW,
            )
            .unwrap();
        assert_eq!(report.workload, "checkout");
        assert_eq!(report.status, Status::Failing);
        assert_eq!(
            report.text,
            "0 of 2 ready: BackOff: Back-off restarting failed container"
        );

        // The longer name wins when both could have made the pod.
        let report = b.warning(
            "shop",
            "Pod",
            "checkout-worker-5f6d7c8b9-abcde",
            "Unhealthy: Readiness probe failed".into(),
            NOW,
            NOW,
        );
        assert_eq!(report, None, "checkout-worker is healthy, so nothing moves");
        let worker = b
            .workload(
                "Deployment",
                "shop",
                "checkout-worker",
                ("worker".into(), None),
                counts(0, 1),
                NOW,
            )
            .unwrap();
        assert_eq!(
            worker.text,
            "0 of 1 ready: Unhealthy: Readiness probe failed"
        );
    }

    #[test]
    fn the_first_warning_stays_the_reason_while_unhealthy() {
        let mut b = board();
        b.workload(
            "Deployment",
            "shop",
            "web",
            ("web".into(), None),
            counts(0, 2),
            NOW,
        );
        let first = b.warning(
            "shop",
            "Pod",
            "web-6b7f9d5c4-aaaaa",
            "Unhealthy: probe to 10.0.0.1 failed".into(),
            NOW,
            NOW,
        );
        assert_eq!(
            summary(first),
            Some((
                Status::Failing,
                "0 of 2 ready: Unhealthy: probe to 10.0.0.1 failed".into()
            ))
        );
        let later = NOW + Duration::minutes(8);
        let repeat = b.warning(
            "shop",
            "Pod",
            "web-6b7f9d5c4-bbbbb",
            "Unhealthy: probe to 10.0.0.2 failed".into(),
            later,
            later,
        );
        assert_eq!(repeat, None, "a repeat only keeps the reason fresh");
        let report = b.workload(
            "Deployment",
            "shop",
            "web",
            ("web".into(), None),
            counts(1, 2),
            later + Duration::minutes(8),
        );
        assert_eq!(
            summary(report),
            Some((
                Status::Affected,
                "1 of 2 ready: Unhealthy: probe to 10.0.0.1 failed".into()
            ))
        );
    }

    #[test]
    fn a_stuck_rollout_is_affected_while_old_pods_serve() {
        let mut b = board();
        let rolling = Readiness {
            ready: 3,
            desired: 3,
            updated: 1,
            pods: 4,
        };
        let set = |b: &mut Board| {
            summary(b.workload(
                "Deployment",
                "shop",
                "checkout",
                ("checkout".into(), None),
                rolling,
                NOW,
            ))
        };
        assert_eq!(
            set(&mut b),
            Some((Status::Healthy, "3 of 3 ready".into())),
            "a rollout with no warning is just rolling"
        );
        let report = b.warning(
            "shop",
            "Pod",
            "checkout-5c8d7f9b6-zzzzz",
            "Failed: Error: ErrImagePull".into(),
            NOW,
            NOW,
        );
        assert_eq!(
            summary(report),
            Some((
                Status::Affected,
                "3 of 3 ready, 1 of 3 updated: Failed: Error: ErrImagePull".into()
            ))
        );
    }

    #[test]
    fn a_stuck_rollout_of_one_replica_is_affected_while_the_old_pod_serves() {
        // The new pod counts as updated as soon as it exists, so only the
        // old pod still running shows the rollout hasn't finished.
        let mut b = board();
        let rolling = Readiness {
            ready: 1,
            desired: 1,
            updated: 1,
            pods: 2,
        };
        assert_eq!(
            summary(b.workload(
                "Deployment",
                "shop",
                "web",
                ("web".into(), None),
                rolling,
                NOW
            )),
            Some((Status::Healthy, "1 of 1 ready".into()))
        );
        let report = b.warning(
            "shop",
            "Pod",
            "web-7d4b9c8f5-abcde",
            "Failed: Failed to pull image".into(),
            NOW,
            NOW,
        );
        assert_eq!(
            summary(report),
            Some((
                Status::Affected,
                "1 of 1 ready, 1 old pod still serving: Failed: Failed to pull image".into()
            ))
        );
        let done = Readiness { pods: 1, ..rolling };
        assert_eq!(
            summary(b.workload("Deployment", "shop", "web", ("web".into(), None), done, NOW)),
            Some((Status::Healthy, "1 of 1 ready".into())),
            "once the old pod is gone the rollout is done"
        );
    }

    #[test]
    fn a_warning_before_its_workload_is_kept_for_it() {
        let mut b = board();
        let early = b.warning(
            "shop",
            "Pod",
            "search-7d99cb675d-mmk7d",
            "Unhealthy: Readiness probe failed".into(),
            NOW,
            NOW,
        );
        assert_eq!(early, None);
        let report = b.workload(
            "Deployment",
            "shop",
            "search",
            ("search".into(), None),
            counts(0, 2),
            NOW,
        );
        assert_eq!(
            summary(report),
            Some((
                Status::Failing,
                "0 of 2 ready: Unhealthy: Readiness probe failed".into()
            ))
        );
        assert!(b.pending.is_empty());
    }

    #[test]
    fn pod_names_must_fit_the_controllers_pattern() {
        let mut b = board();
        b.workload(
            "Deployment",
            "shop",
            "web",
            ("web".into(), None),
            counts(0, 1),
            NOW,
        );
        b.workload(
            "StatefulSet",
            "shop",
            "db",
            ("db".into(), None),
            counts(0, 1),
            NOW,
        );
        b.workload(
            "DaemonSet",
            "shop",
            "logs",
            ("logs".into(), None),
            counts(0, 1),
            NOW,
        );
        let owner = |b: &Board, kind, name| b.owner("shop", kind, name).map(|k| k.name);
        assert_eq!(
            owner(&b, "Pod", "web-6b7f9d5c4-q8w2e").as_deref(),
            Some("web")
        );
        assert_eq!(
            owner(&b, "ReplicaSet", "web-6b7f9d5c4").as_deref(),
            Some("web")
        );
        assert_eq!(owner(&b, "Pod", "db-0").as_deref(), Some("db"));
        assert_eq!(owner(&b, "Pod", "logs-k2j4h").as_deref(), Some("logs"));
        assert_eq!(owner(&b, "Pod", "web-standalone"), None);
        assert_eq!(owner(&b, "Pod", "db-primary"), None);
        assert_eq!(owner(&b, "Deployment", "web").as_deref(), Some("web"));
        assert_eq!(b.owner("other", "Pod", "web-6b7f9d5c4-q8w2e"), None);
    }

    #[test]
    fn a_message_is_masked_before_it_is_cut() {
        let token = "glpat-abcdefghijklmnopqrst";
        let message = format!("{} {token} more", "x".repeat(MESSAGE_CHARS - 10));
        let text = warning_message(&message);
        assert!(!text.contains("glpat-abc"), "{text}");
        assert!(text.chars().count() <= MESSAGE_CHARS);
    }

    #[test]
    fn a_warning_dated_ahead_counts_from_now() {
        let mut b = board();
        b.workload(
            "Deployment",
            "shop",
            "web",
            ("web".into(), None),
            counts(0, 1),
            NOW,
        );
        let ahead = NOW + Duration::days(365);
        assert!(
            b.warning("shop", "Deployment", "web", "BackOff".into(), ahead, NOW)
                .is_some()
        );
        let later = NOW + Duration::minutes(11);
        let report = b.workload(
            "Deployment",
            "shop",
            "web",
            ("web".into(), None),
            counts(0, 1),
            later,
        );
        assert_eq!(
            summary(report),
            Some((Status::Failing, "0 of 1 ready".into())),
            "the warning faded 10 minutes after now, not after its date"
        );
    }

    #[test]
    fn old_warnings_are_ignored_and_fade() {
        let mut b = board();
        b.workload(
            "Deployment",
            "shop",
            "web",
            ("web".into(), None),
            counts(0, 1),
            NOW,
        );
        let old = NOW - Duration::minutes(11);
        assert_eq!(
            b.warning("shop", "Deployment", "web", "Old".into(), old, NOW),
            None
        );

        let at = NOW - Duration::minutes(5);
        assert!(
            b.warning("shop", "Deployment", "web", "BackOff".into(), at, NOW)
                .is_some()
        );
        let later = NOW + Duration::minutes(6);
        let report = b.workload(
            "Deployment",
            "shop",
            "web",
            ("web".into(), None),
            counts(0, 1),
            later,
        );
        assert_eq!(
            summary(report),
            Some((Status::Failing, "0 of 1 ready".into()))
        );
    }

    #[test]
    fn deleted_workloads_and_ones_a_relist_misses_are_gone() {
        let mut b = board();
        b.workload(
            "Deployment",
            "shop",
            "web",
            ("web".into(), None),
            counts(1, 1),
            NOW,
        );
        b.workload(
            "Deployment",
            "shop",
            "api",
            ("api".into(), None),
            counts(1, 1),
            NOW,
        );
        let gone = b.deleted("Deployment", "shop", "web", NOW).unwrap();
        assert_eq!((gone.status, gone.text.as_str()), (Status::Gone, "Deleted"));

        b.begin_list("Deployment");
        let missed = b.end_list("Deployment", NOW);
        assert_eq!(missed.len(), 1);
        assert_eq!(missed[0].workload, "api");
        assert_eq!(missed[0].status, Status::Gone);
    }
}
