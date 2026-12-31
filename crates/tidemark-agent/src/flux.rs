//! Flux reconciles, from each Kustomization's status.
//!
//! A Kustomization that applies a new revision becomes a change carrying that
//! revision's commit, so the push that made it joins. While a reconcile runs
//! and after it ends, [`Syncs`] remembers it as `flux:<namespace>/<name>`, so
//! a workload change Flux wrote during it carries the same `flux-apply:`
//! revision and joins too. Flux's labels on the workload name the
//! Kustomization, and its write time must fall within the reconcile.

use std::{collections::HashMap, sync::Arc};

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
    argocd::{Run, Syncs},
    push::Buffer,
    watch::{SERVICE_LABEL, key_safe},
};

const GROUP: &str = "kustomize.toolkit.fluxcd.io";
const VERSION: &str = "v1";
/// The labels Flux puts on every object a Kustomization applies.
const NAME_LABEL: &str = "kustomize.toolkit.fluxcd.io/name";
const NAMESPACE_LABEL: &str = "kustomize.toolkit.fluxcd.io/namespace";

/// What `Kustomization.spec` and `.status` say that this reads.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Kustomization {
    #[serde(default)]
    spec: Spec,
    #[serde(default)]
    status: Status,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Spec {
    target_namespace: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    #[serde(default)]
    conditions: Vec<Condition>,
    last_applied_revision: Option<String>,
    last_attempted_revision: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Condition {
    #[serde(rename = "type")]
    kind: String,
    status: String,
    last_transition_time: Option<String>,
}

impl Status {
    fn condition(&self, kind: &str) -> Option<&Condition> {
        self.conditions.iter().find(|c| c.kind == kind)
    }
}

/// The `flux:` name a Kustomization's runs are kept under, from the labels
/// Flux puts on what it applies.
pub fn applied_by(meta: &ObjectMeta) -> Option<String> {
    let labels = meta.labels.as_ref()?;
    let name = labels.get(NAME_LABEL).filter(|n| !n.is_empty())?;
    let namespace = labels.get(NAMESPACE_LABEL).filter(|n| !n.is_empty())?;
    Some(format!("flux:{namespace}/{name}"))
}

pub struct Tracker {
    cluster: Arc<str>,
    offline_since: Option<OffsetDateTime>,
    syncs: Syncs,
    /// Whether the first list has finished.
    listed: bool,
    /// When each Kustomization's running reconcile started, by namespace and
    /// name.
    started: HashMap<String, OffsetDateTime>,
    /// The last revision reported for each Kustomization, applied or failed.
    reported: HashMap<String, String>,
}

impl Tracker {
    pub fn new(cluster: Arc<str>, offline_since: Option<OffsetDateTime>, syncs: Syncs) -> Self {
        Self {
            cluster,
            offline_since,
            syncs,
            listed: false,
            started: HashMap::new(),
            reported: HashMap::new(),
        }
    }

    fn seen(&mut self, object: &DynamicObject) -> Option<IncomingChange> {
        let name = object.name_any();
        let namespace = object.namespace().unwrap_or_default();
        let key = format!("{namespace}/{name}");
        let synced = format!("flux:{key}");
        let ks: Kustomization = serde_json::from_value(object.data.clone()).unwrap_or_default();
        let status = &ks.status;

        // Flux marks a reconcile as running with Reconciling=True before it
        // applies anything, and clears it when Ready settles.
        let reconciling = status
            .condition("Reconciling")
            .filter(|c| c.status == "True")
            .and_then(|c| time(c.last_transition_time.as_deref()));
        if let Some(started) = reconciling {
            self.started.insert(key.clone(), started);
            self.syncs
                .record([synced], Some(&self.run(&key, started, None)));
            return None;
        }
        let ready = status.condition("Ready")?;
        let failed = match ready.status.as_str() {
            "True" => false,
            "False" => true,
            _ => return None,
        };
        let finished = time(ready.last_transition_time.as_deref())?;
        let started = self.started.get(&key).copied().unwrap_or(finished);
        let run = self.run(&key, started, Some(finished));
        self.syncs.record([synced], Some(&run));

        let revision = if failed {
            status.last_attempted_revision.as_deref()
        } else {
            status.last_applied_revision.as_deref()
        }
        .filter(|r| !r.is_empty())?;
        // A failure to apply what is already applied isn't a new revision.
        if failed && status.last_applied_revision.as_deref() == Some(revision) {
            return None;
        }
        // Flux reconciles on a timer; only a new revision is a change.
        if self.reported.get(&key).map(String::as_str) == Some(revision) {
            return None;
        }
        self.reported.insert(key.clone(), revision.to_owned());
        // On the first list, only applies that ended while the agent was away.
        let found_late = !self.listed;
        if found_late && self.offline_since.is_none_or(|since| finished <= since) {
            return None;
        }

        let at = short(revision);
        let mut revisions: Vec<String> = commit(revision).into_iter().collect();
        revisions.push(run.revision);
        Some(IncomingChange {
            occurred_at: finished,
            source: Source::Flux,
            kind: Kind::Deploy,
            action: "apply".to_owned(),
            // Flux's kustomize-controller applies every revision itself.
            actor: "flux".to_owned(),
            target: Target {
                cluster: Some(self.cluster.to_string()),
                // Where it applies to, so teams that cover it see it.
                namespace: ks
                    .spec
                    .target_namespace
                    .filter(|ns| !ns.is_empty())
                    .or_else(|| object.namespace()),
                resource_type: Some("Kustomization".to_owned()),
                name: Some(name.clone()),
                ..Target::default()
            },
            service: object.labels().get(SERVICE_LABEL).cloned(),
            summary: if failed {
                format!("Apply of {name} at {at} failed")
            } else {
                format!("Applied {name} at {at}")
            },
            diff: None,
            risk: Kind::Deploy.risk(),
            links: Vec::new(),
            raw_ref: format!(
                "flux:{}/{}",
                self.cluster,
                key_safe(&format!("{key}/{}", finished.unix_timestamp()))
            ),
            revisions,
            found_late,
        })
    }

    fn run(&self, key: &str, started: OffsetDateTime, finished: Option<OffsetDateTime>) -> Run {
        let id = format!("{key}/{}", started.unix_timestamp());
        Run {
            revision: format!("flux-apply:{}/{}", self.cluster, key_safe(&id)),
            started,
            finished,
        }
    }
}

impl Collector for Tracker {
    type Record = watcher::Event<DynamicObject>;
    const SOURCE: Source = Source::Flux;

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
                let key = format!(
                    "{}/{}",
                    object.namespace().unwrap_or_default(),
                    object.name_any()
                );
                self.syncs.record([format!("flux:{key}")], None);
                self.started.remove(&key);
                self.reported.remove(&key);
                Vec::new()
            }
        }
    }
}

fn time(text: Option<&str>) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text?, &Rfc3339).ok()
}

/// The commit a source revision names: `main@sha1:<sha>` since Flux 2.0,
/// `main/<sha>` before it. OCI digests and chart versions name none.
fn commit(revision: &str) -> Option<String> {
    let sha = revision
        .rsplit_once("sha1:")
        .map(|(_, sha)| sha)
        .or_else(|| revision.rsplit_once('/').map(|(_, sha)| sha))
        .unwrap_or(revision);
    commit_sha(sha)
}

/// A revision as `flux get` shows it: `main@sha1:279484c0`, or whole.
fn short(revision: &str) -> String {
    match commit(revision) {
        Some(sha) => match revision.split_once("@sha1:") {
            Some((branch, _)) => format!("{branch}@sha1:{}", &sha[..8]),
            None => sha[..8].to_owned(),
        },
        None => revision.to_owned(),
    }
}

fn resource() -> ApiResource {
    ApiResource::from_gvk(&GroupVersionKind::gvk(GROUP, VERSION, "Kustomization"))
}

/// Whether the cluster serves Flux's Kustomizations.
pub async fn installed(client: &Client) -> bool {
    client
        .list_api_group_resources(&format!("{GROUP}/{VERSION}"))
        .await
        .is_ok_and(|list| list.resources.iter().any(|r| r.name == "kustomizations"))
}

/// Watches every Kustomization and queues its applies until the process
/// stops.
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
                    tracing::info!(kind = "Kustomization", "listed");
                }
                for change in tracker.collect(event, OffsetDateTime::now_utc()) {
                    tracing::debug!(summary = change.summary, "apply");
                    buffer.push(change);
                }
            }
            Err(err) => {
                tracing::warn!(kind = "Kustomization", error = %err, "watch failed; retrying");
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
    const OLD: &str = "e59094b8de0f2f91abbe4760a52d9137260252d8";

    pub(crate) fn kustomization(status: &Value) -> DynamicObject {
        let mut ks = DynamicObject::new("payments", &resource()).within("flux-system");
        ks.data = json!({"spec": {"targetNamespace": "shop"}, "status": status});
        ks
    }

    /// A reconcile of `revision` that started at 11:58:00 and is running.
    pub(crate) fn reconciling(applied: &str) -> Value {
        json!({
            "conditions": [
                {"type": "Reconciling", "status": "True", "lastTransitionTime": "2026-12-30T11:58:00Z"},
                {"type": "Ready", "status": "Unknown", "lastTransitionTime": "2026-12-30T11:58:00Z"}
            ],
            "lastAppliedRevision": format!("main@sha1:{applied}"),
            "lastAttemptedRevision": format!("main@sha1:{applied}")
        })
    }

    pub(crate) fn ready(ok: bool, applied: &str, attempted: &str) -> Value {
        json!({
            "conditions": [
                {"type": "Ready", "status": if ok { "True" } else { "False" }, "lastTransitionTime": "2026-12-30T11:58:40Z"}
            ],
            "lastAppliedRevision": format!("main@sha1:{applied}"),
            "lastAttemptedRevision": format!("main@sha1:{attempted}")
        })
    }

    pub(crate) fn listed(syncs: &Syncs) -> Tracker {
        let mut tracker = Tracker::new("prod".into(), None, syncs.clone());
        let before = kustomization(&ready(true, OLD, OLD));
        assert!(tracker.collect(Event::InitApply(before), NOW).is_empty());
        assert!(tracker.collect(Event::InitDone, NOW).is_empty());
        tracker
    }

    #[test]
    fn applying_a_new_revision_is_one_change_with_its_commit() {
        let mut tracker = listed(&Syncs::default());
        assert!(
            tracker
                .collect(Event::Apply(kustomization(&reconciling(OLD))), NOW)
                .is_empty()
        );
        let done = kustomization(&ready(true, SHA, SHA));
        let [change] = tracker
            .collect(Event::Apply(done.clone()), NOW)
            .try_into()
            .unwrap();
        assert_eq!(change.source, Source::Flux);
        assert_eq!(change.summary, "Applied payments at main@sha1:279484c0");
        assert_eq!(change.actor, "flux");
        assert_eq!(change.occurred_at, datetime!(2026-12-30 11:58:40 UTC));
        assert_eq!(change.target.namespace.as_deref(), Some("shop"));
        assert_eq!(
            change.target.resource_type.as_deref(),
            Some("Kustomization")
        );
        assert_eq!(
            change.revisions,
            [
                SHA.to_owned(),
                "flux-apply:prod/flux-system/payments/1798631880".to_owned()
            ]
        );
        assert_eq!(change.raw_ref, "flux:prod/flux-system/payments/1798631920");
        assert!(!change.found_late);
        // Later reconciles of the same revision change nothing.
        assert!(tracker.collect(Event::Apply(done), NOW).is_empty());
    }

    #[test]
    fn a_failed_apply_of_a_new_revision_says_so_once() {
        let mut tracker = listed(&Syncs::default());
        let failed = kustomization(&ready(false, OLD, SHA));
        let [change] = tracker
            .collect(Event::Apply(failed.clone()), NOW)
            .try_into()
            .unwrap();
        assert_eq!(
            change.summary,
            "Apply of payments at main@sha1:279484c0 failed"
        );
        assert!(tracker.collect(Event::Apply(failed), NOW).is_empty());
        // Failing to reapply what is already applied isn't news.
        let mut tracker = listed(&Syncs::default());
        assert!(
            tracker
                .collect(Event::Apply(kustomization(&ready(false, OLD, OLD))), NOW)
                .is_empty()
        );
    }

    #[test]
    fn first_list_reports_only_applies_while_the_agent_was_away() {
        let away = datetime!(2026-12-30 11:50 UTC);
        let mut tracker = Tracker::new("prod".into(), Some(away), Syncs::default());
        let [change] = tracker
            .collect(Event::InitApply(kustomization(&ready(true, SHA, SHA))), NOW)
            .try_into()
            .unwrap();
        assert!(change.found_late);
        let mut tracker = Tracker::new("prod".into(), None, Syncs::default());
        assert!(
            tracker
                .collect(Event::InitApply(kustomization(&ready(true, SHA, SHA))), NOW)
                .is_empty()
        );
    }

    #[test]
    fn revisions_name_their_commit_in_either_format() {
        assert_eq!(commit(&format!("main@sha1:{SHA}")).as_deref(), Some(SHA));
        assert_eq!(commit(&format!("main/{SHA}")).as_deref(), Some(SHA));
        assert_eq!(commit("latest@sha256:abcd"), None);
        assert_eq!(short("6.5.1"), "6.5.1");
        assert_eq!(short(&format!("main/{SHA}")), "279484c0");
    }
}
