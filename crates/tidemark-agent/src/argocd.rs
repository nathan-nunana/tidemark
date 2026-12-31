//! Argo CD syncs, from each Application's last operation.
//!
//! A finished sync becomes a change. While a sync runs and after it ends,
//! [`Syncs`] remembers it, so a workload change Argo CD wrote during the sync
//! carries the same `argocd-sync:` revision and joins it. The Application's
//! tracking label or annotation on the workload names the app, and its write
//! time must fall within the sync.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use futures_util::StreamExt;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::{
    Api, Client, ResourceExt,
    api::{ApiResource, DynamicObject, GroupVersionKind},
    runtime::{WatchStreamExt, watcher},
};
use serde::Deserialize;
use tidemark_core::{Collector, IncomingChange, Kind, Source, Target, commit_sha};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    push::Buffer,
    watch::{SERVICE_LABEL, key_safe},
};

const GROUP: &str = "argoproj.io";
const VERSION: &str = "v1alpha1";
/// Annotation tracking, Argo CD's default since 3.0: `<app>:<group>/<kind>:<namespace>/<name>`.
const TRACKING_ANNOTATION: &str = "argocd.argoproj.io/tracking-id";
/// Label tracking, the default before 3.0.
const TRACKING_LABEL: &str = "app.kubernetes.io/instance";

/// What `Application.spec` and `.status` say that this reads.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Application {
    #[serde(default)]
    spec: Spec,
    #[serde(default)]
    status: Status,
}

#[derive(Debug, Default, Deserialize)]
struct Spec {
    #[serde(default)]
    destination: Destination,
}

#[derive(Debug, Default, Deserialize)]
struct Destination {
    namespace: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    operation_state: Option<OperationState>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OperationState {
    #[serde(default)]
    operation: Operation,
    #[serde(default)]
    phase: String,
    started_at: Option<String>,
    finished_at: Option<String>,
    #[serde(default)]
    sync_result: Revisions,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Operation {
    #[serde(default)]
    initiated_by: InitiatedBy,
    #[serde(default)]
    sync: Revisions,
}

#[derive(Debug, Default, Deserialize)]
struct InitiatedBy {
    username: Option<String>,
    #[serde(default)]
    automated: bool,
}

/// A sync names one revision, or one per source for a multi-source app.
#[derive(Debug, Default, Deserialize)]
struct Revisions {
    revision: Option<String>,
    #[serde(default)]
    revisions: Vec<String>,
}

impl Revisions {
    fn all(&self) -> impl Iterator<Item = &str> {
        self.revision
            .iter()
            .chain(&self.revisions)
            .map(String::as_str)
    }
}

/// One sync of one app, or one Flux reconcile, as long as it is the latest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Run {
    /// The `argocd-sync:`, `flux-apply:` or `helm-release:` revision its
    /// changes share.
    pub(crate) revision: String,
    pub(crate) started: OffsetDateTime,
    pub(crate) finished: Option<OffsetDateTime>,
}

/// Each app's latest sync, by the names tracking gives it, each Flux
/// Kustomization's latest reconcile, as `flux:<namespace>/<name>`, and each
/// Helm release's latest deploy, as `helm:<namespace>/<name>`. Shared between
/// the Application, Kustomization and release watchers and the workload
/// watchers.
#[derive(Debug, Clone, Default)]
pub struct Syncs(Arc<Mutex<HashMap<String, Run>>>);

impl Syncs {
    pub(crate) fn record(&self, names: impl IntoIterator<Item = String>, run: Option<&Run>) {
        let mut runs = self.0.lock().expect("no panics while held");
        for name in names {
            match &run {
                Some(run) => runs.insert(name, (*run).clone()),
                None => runs.remove(&name),
            };
        }
    }

    /// The sync revision for an object Argo CD, Flux or Helm tracks, when the
    /// object was written while that app's latest sync, reconcile or deploy
    /// ran.
    pub fn revision_for(&self, meta: &ObjectMeta, written: OffsetDateTime) -> Option<String> {
        let runs = self.0.lock().expect("no panics while held");
        let run = tracked_by(meta)
            .and_then(|app| runs.get(app))
            .or_else(|| runs.get(&crate::flux::applied_by(meta)?))
            .or_else(|| runs.get(&crate::helm::released_by(meta)?))?;
        (run.started <= written && run.finished.is_none_or(|end| written <= end))
            .then(|| run.revision.clone())
    }
}

/// The app that tracks an object, as tracking names it: the app's name, or
/// `<namespace>_<name>` for an app outside Argo CD's own namespace.
fn tracked_by(meta: &ObjectMeta) -> Option<&str> {
    let annotated = meta
        .annotations
        .as_ref()
        .and_then(|a| a.get(TRACKING_ANNOTATION))
        .and_then(|id| id.split_once(':'))
        .map(|(app, _)| app);
    annotated
        .or_else(|| {
            meta.labels
                .as_ref()
                .and_then(|l| l.get(TRACKING_LABEL))
                .map(String::as_str)
        })
        .filter(|app| !app.is_empty())
}

pub struct Tracker {
    cluster: Arc<str>,
    offline_since: Option<OffsetDateTime>,
    syncs: Syncs,
    /// Whether the first list has finished.
    listed: bool,
    /// The last sync reported for each app, by namespace and name.
    reported: HashMap<String, String>,
}

impl Tracker {
    pub fn new(cluster: Arc<str>, offline_since: Option<OffsetDateTime>, syncs: Syncs) -> Self {
        Self {
            cluster,
            offline_since,
            syncs,
            listed: false,
            reported: HashMap::new(),
        }
    }

    fn seen(&mut self, object: &DynamicObject) -> Option<IncomingChange> {
        let name = object.name_any();
        let namespace = object.namespace().unwrap_or_default();
        let names = [name.clone(), format!("{namespace}_{name}")];
        let app: Application = serde_json::from_value(object.data.clone()).unwrap_or_default();
        let Some(state) = app.status.operation_state else {
            self.syncs.record(names, None);
            return None;
        };
        let started = time(state.started_at.as_deref())?;
        let finished = time(state.finished_at.as_deref());
        let key = format!("{namespace}/{name}/{}", started.unix_timestamp());
        let revision = format!("argocd-sync:{}/{}", self.cluster, key_safe(&key));
        self.syncs.record(
            names,
            Some(&Run {
                revision: revision.clone(),
                started,
                finished,
            }),
        );
        let finished = finished?;
        let failed = match state.phase.as_str() {
            "Succeeded" => false,
            "Failed" | "Error" => true,
            _ => return None,
        };
        let app_key = format!("{namespace}/{name}");
        if self.reported.get(&app_key) == Some(&key) {
            return None;
        }
        // On the first list, only syncs that ended while the agent was away.
        let found_late = !self.listed;
        if found_late && self.offline_since.is_none_or(|since| finished <= since) {
            self.reported.insert(app_key, key);
            return None;
        }
        self.reported.insert(app_key, key.clone());

        let revisions: Vec<&str> = state
            .sync_result
            .all()
            .chain(state.operation.sync.all())
            .collect();
        let to = revisions
            .first()
            .map(|r| format!(" to {}", short(r)))
            .unwrap_or_default();
        let initiated = state.operation.initiated_by;
        let actor = initiated
            .username
            .filter(|u| !u.trim().is_empty())
            // An automated sync is Argo CD's own.
            .or_else(|| initiated.automated.then(|| "argocd".to_owned()))
            .unwrap_or_else(|| "unknown".to_owned());
        let mut shared = Vec::new();
        for sha in revisions.iter().filter_map(|r| commit_sha(r)) {
            if !shared.contains(&sha) {
                shared.push(sha);
            }
        }
        shared.push(revision);
        Some(IncomingChange {
            occurred_at: finished,
            source: Source::Argocd,
            kind: Kind::Deploy,
            action: "sync".to_owned(),
            actor,
            target: Target {
                cluster: Some(self.cluster.to_string()),
                // Where the app's resources live, so teams that cover it see it.
                namespace: app
                    .spec
                    .destination
                    .namespace
                    .filter(|ns| !ns.is_empty())
                    .or_else(|| object.namespace()),
                resource_type: Some("Application".to_owned()),
                name: Some(name.clone()),
                ..Target::default()
            },
            service: object.labels().get(SERVICE_LABEL).cloned(),
            summary: if failed {
                format!("Sync of {name}{to} failed")
            } else {
                format!("Synced {name}{to}")
            },
            diff: None,
            risk: Kind::Deploy.risk(),
            links: Vec::new(),
            raw_ref: format!("argocd:{}/{}", self.cluster, key_safe(&key)),
            revisions: shared,
            found_late,
        })
    }
}

impl Collector for Tracker {
    type Record = watcher::Event<DynamicObject>;
    const SOURCE: Source = Source::Argocd;

    fn collect(&mut self, event: Self::Record, _: OffsetDateTime) -> Vec<IncomingChange> {
        match event {
            watcher::Event::Init => Vec::new(),
            watcher::Event::InitApply(object) | watcher::Event::Apply(object) => {
                self.seen(&object).into_iter().collect()
            }
            watcher::Event::InitDone => {
                self.listed = true;
                Vec::new()
            }
            watcher::Event::Delete(object) => {
                let name = object.name_any();
                let namespace = object.namespace().unwrap_or_default();
                self.syncs
                    .record([name.clone(), format!("{namespace}_{name}")], None);
                self.reported.remove(&format!("{namespace}/{name}"));
                Vec::new()
            }
        }
    }
}

fn time(text: Option<&str>) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text?, &Rfc3339).ok()
}

/// A commit as Argo CD's UI shows it; other revisions, such as chart
/// versions, whole.
fn short(revision: &str) -> &str {
    if commit_sha(revision).is_some() {
        &revision[..8]
    } else {
        revision
    }
}

fn resource() -> ApiResource {
    ApiResource::from_gvk(&GroupVersionKind::gvk(GROUP, VERSION, "Application"))
}

/// Whether the cluster serves Argo CD's Applications.
pub async fn installed(client: &Client) -> bool {
    client
        .list_api_group_resources(&format!("{GROUP}/{VERSION}"))
        .await
        .is_ok_and(|list| list.resources.iter().any(|r| r.name == "applications"))
}

/// Watches every Application and queues its syncs until the process stops.
pub async fn run(
    client: Client,
    cluster: Arc<str>,
    offline_since: Option<OffsetDateTime>,
    syncs: Syncs,
    buffer: Buffer,
) {
    let mut tracker = Tracker::new(cluster, offline_since, syncs);
    let api = Api::<DynamicObject>::all_with(client, &resource());
    let mut events = watcher(api, watcher::Config::default())
        .default_backoff()
        .boxed();
    while let Some(event) = events.next().await {
        match event {
            Ok(event) => {
                if matches!(event, watcher::Event::InitDone) {
                    tracing::info!(kind = "Application", "listed");
                }
                for change in tracker.collect(event, OffsetDateTime::now_utc()) {
                    tracing::debug!(summary = change.summary, "sync");
                    buffer.push(change);
                }
            }
            Err(err) => {
                tracing::warn!(kind = "Application", error = %err, "watch failed; retrying");
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use kube::runtime::watcher::Event;
    use serde_json::{Value, json};
    use time::macros::datetime;

    use super::*;

    const NOW: OffsetDateTime = datetime!(2026-12-30 12:00 UTC);
    pub(crate) const SHA: &str = "279484c09fbe69ededfced8c1bb6e6d24616b468";

    pub(crate) fn application(operation_state: &Value) -> DynamicObject {
        let mut app = DynamicObject::new("payments", &resource()).within("argocd");
        app.data = json!({
            "spec": {"destination": {"namespace": "shop"}},
            "status": {"operationState": operation_state},
        });
        app
    }

    pub(crate) fn sync(phase: &str, finished: Option<&str>) -> Value {
        json!({
            "operation": {
                "initiatedBy": {"automated": true},
                "sync": {"revision": SHA}
            },
            "phase": phase,
            "startedAt": "2026-12-30T11:58:00Z",
            "finishedAt": finished,
            "syncResult": {"revision": SHA}
        })
    }

    pub(crate) fn listed(syncs: &Syncs) -> Tracker {
        let mut tracker = Tracker::new("prod".into(), None, syncs.clone());
        assert!(tracker.collect(Event::Init, NOW).is_empty());
        assert!(tracker.collect(Event::InitDone, NOW).is_empty());
        tracker
    }

    #[test]
    fn a_finished_sync_is_one_change() {
        let mut tracker = listed(&Syncs::default());
        let running = application(&sync("Running", None));
        assert!(tracker.collect(Event::Apply(running), NOW).is_empty());

        let done = application(&sync("Succeeded", Some("2026-12-30T11:58:40Z")));
        let [change] = tracker
            .collect(Event::Apply(done.clone()), NOW)
            .try_into()
            .unwrap();
        assert_eq!(change.summary, "Synced payments to 279484c0");
        assert_eq!(change.source, Source::Argocd);
        assert_eq!(change.actor, "argocd");
        assert_eq!(change.occurred_at, datetime!(2026-12-30 11:58:40 UTC));
        assert_eq!(change.target.namespace.as_deref(), Some("shop"));
        assert_eq!(change.target.name.as_deref(), Some("payments"));
        assert_eq!(
            change.revisions,
            [
                SHA.to_owned(),
                "argocd-sync:prod/argocd/payments/1798631880".to_owned()
            ]
        );
        assert_eq!(change.raw_ref, "argocd:prod/argocd/payments/1798631880");
        assert!(!change.found_late);
        // Status keeps changing after the sync; it is reported once.
        assert!(tracker.collect(Event::Apply(done), NOW).is_empty());
    }

    #[test]
    fn a_failed_sync_says_so_and_names_who_started_it() {
        let mut tracker = listed(&Syncs::default());
        let mut state = sync("Failed", Some("2026-12-30T11:58:40Z"));
        state["operation"]["initiatedBy"] = json!({"username": "ama"});
        let [change] = tracker
            .collect(Event::Apply(application(&state)), NOW)
            .try_into()
            .unwrap();
        assert_eq!(change.summary, "Sync of payments to 279484c0 failed");
        assert_eq!(change.actor, "ama");
    }

    #[test]
    fn without_an_initiator_the_actor_is_unknown() {
        let mut tracker = listed(&Syncs::default());
        let mut state = sync("Succeeded", Some("2026-12-30T11:58:40Z"));
        state["operation"]["initiatedBy"] = json!({});
        state["syncResult"] = json!({"revision": "1.4.2"});
        state["operation"]["sync"] = json!({});
        let [change] = tracker
            .collect(Event::Apply(application(&state)), NOW)
            .try_into()
            .unwrap();
        assert_eq!(change.actor, "unknown");
        assert_eq!(change.summary, "Synced payments to 1.4.2");
        assert_eq!(change.revisions.len(), 1, "only the sync revision");
    }

    #[test]
    fn first_list_reports_only_syncs_since_the_agent_was_last_heard() {
        let since = datetime!(2026-12-30 11:58:20 UTC);
        let mut tracker = Tracker::new("prod".into(), Some(since), Syncs::default());
        tracker.collect(Event::Init, NOW);
        let old = application(&sync("Succeeded", Some("2026-12-30T11:58:10Z")));
        assert!(tracker.collect(Event::InitApply(old), NOW).is_empty());

        let mut tracker = Tracker::new("prod".into(), Some(since), Syncs::default());
        tracker.collect(Event::Init, NOW);
        let recent = application(&sync("Succeeded", Some("2026-12-30T11:58:40Z")));
        let [change] = tracker
            .collect(Event::InitApply(recent), NOW)
            .try_into()
            .unwrap();
        assert!(change.found_late);

        let mut tracker = Tracker::new("prod".into(), None, Syncs::default());
        tracker.collect(Event::Init, NOW);
        let any = application(&sync("Succeeded", Some("2026-12-30T11:58:40Z")));
        assert!(tracker.collect(Event::InitApply(any), NOW).is_empty());
    }

    #[test]
    fn objects_written_during_a_sync_share_its_revision() {
        let syncs = Syncs::default();
        let mut tracker = listed(&syncs);
        tracker.collect(Event::Apply(application(&sync("Running", None))), NOW);
        let label = |key: &str, value: &str| ObjectMeta {
            labels: Some([(key.to_owned(), value.to_owned())].into()),
            ..ObjectMeta::default()
        };
        let by_label = label(TRACKING_LABEL, "payments");
        let by_annotation = ObjectMeta {
            annotations: Some(
                [(
                    TRACKING_ANNOTATION.to_owned(),
                    "argocd_payments:apps/Deployment:shop/payments".to_owned(),
                )]
                .into(),
            ),
            ..ObjectMeta::default()
        };
        let during = datetime!(2026-12-30 11:58:30 UTC);
        let revision = Some("argocd-sync:prod/argocd/payments/1798631880".to_owned());
        assert_eq!(syncs.revision_for(&by_label, during), revision);
        assert_eq!(syncs.revision_for(&by_annotation, during), revision);
        let before = datetime!(2026-12-30 11:57:59 UTC);
        assert_eq!(syncs.revision_for(&by_label, before), None);
        assert_eq!(
            syncs.revision_for(&label(TRACKING_LABEL, "cart"), during),
            None
        );
        assert_eq!(syncs.revision_for(&ObjectMeta::default(), during), None);

        let done = application(&sync("Succeeded", Some("2026-12-30T11:58:40Z")));
        tracker.collect(Event::Apply(done), NOW);
        let after = datetime!(2026-12-30 11:59:00 UTC);
        assert_eq!(syncs.revision_for(&by_label, during), revision);
        assert_eq!(syncs.revision_for(&by_label, after), None);
    }
}
