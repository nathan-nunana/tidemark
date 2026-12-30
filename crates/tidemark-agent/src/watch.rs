//! One watcher per type. The initial list records a baseline; after that, any
//! difference in the compared part of an object becomes a change.

use std::{collections::HashMap, marker::PhantomData, sync::Arc};

use futures_util::StreamExt;
use kube::{
    Api, Client, ResourceExt,
    runtime::{WatchStreamExt, watcher},
};
use serde_json::Value;
use tidemark_core::{IncomingChange, Kind, Risk, Source, Target};
use time::OffsetDateTime;

use crate::{
    configmap::Hasher,
    diff,
    object::{Watched, summarise},
    push::Buffer,
};

/// The label Tidemark reads a change's service from.
const SERVICE_LABEL: &str = "app.kubernetes.io/name";

#[derive(Debug)]
pub struct Tracker<K> {
    cluster: Arc<str>,
    hasher: Hasher,
    /// The compared part of each object, by namespace and name. `ConfigMap`
    /// values are already hashed here.
    known: HashMap<String, Value>,
    /// The baseline being listed, until `InitDone` replaces `known` with it.
    listing: Option<HashMap<String, Value>>,
    _kind: PhantomData<K>,
}

impl<K: Watched> Tracker<K> {
    pub fn new(cluster: Arc<str>, hasher: Hasher) -> Self {
        Self {
            cluster,
            hasher,
            known: HashMap::new(),
            listing: None,
            _kind: PhantomData,
        }
    }

    pub fn on_event(
        &mut self,
        event: watcher::Event<K>,
        now: OffsetDateTime,
    ) -> Option<IncomingChange> {
        match event {
            watcher::Event::Init => {
                self.listing = Some(HashMap::new());
                None
            }
            watcher::Event::InitApply(object) => {
                let compared = object.compared(&self.hasher);
                self.listing
                    .get_or_insert_with(HashMap::new)
                    .insert(key(&object), compared);
                None
            }
            watcher::Event::InitDone => {
                // A relist after an outage replaces the baseline without
                // reporting what changed meanwhile; marking those changes as
                // found late is the next part of this work.
                if let Some(listed) = self.listing.take() {
                    self.known = listed;
                }
                None
            }
            watcher::Event::Apply(object) => {
                let compared = object.compared(&self.hasher);
                match self.known.insert(key(&object), compared.clone()) {
                    None => Some(self.change(&object, "create", None, now)),
                    Some(old) if old == compared => None,
                    Some(old) => {
                        let patch = diff::patch(&old, &compared);
                        Some(self.change(&object, "update", Some(patch), now))
                    }
                }
            }
            watcher::Event::Delete(object) => {
                self.known.remove(&key(&object));
                Some(self.change(&object, "delete", None, now))
            }
        }
    }

    fn change(
        &self,
        object: &K,
        action: &str,
        patch: Option<Vec<Value>>,
        now: OffsetDateTime,
    ) -> IncomingChange {
        let kind = patch
            .as_deref()
            .map_or_else(|| K::change_kind(&[]), K::change_kind);
        let name = object.name_any();
        let namespace = object.namespace();
        let resource_type = K::kind(&()).into_owned();
        let qualified = namespace
            .as_ref()
            .map_or_else(|| name.clone(), |ns| format!("{ns}/{name}"));
        let diff = patch.map(K::stored_diff);
        let what = match (action, &diff) {
            ("update", Some(diff)) => summarise(diff),
            _ => format!("{action}d"),
        };
        IncomingChange {
            occurred_at: occurred_at(object, action, now),
            source: Source::Kubernetes,
            kind,
            action: action.to_owned(),
            // The watch API doesn't say who made a change; audit logs will.
            actor: "unknown".to_owned(),
            target: Target {
                cluster: Some(self.cluster.to_string()),
                namespace,
                resource_type: Some(resource_type.clone()),
                name: Some(name),
                ..Target::default()
            },
            service: object.labels().get(SERVICE_LABEL).cloned(),
            summary: format!("{resource_type} {qualified}: {what}"),
            diff: diff.map(Value::Array),
            risk: risk(kind),
            links: Vec::new(),
            raw_ref: format!(
                "k8s:{}/{resource_type}/{qualified}/{}{}",
                self.cluster,
                object.resource_version().unwrap_or_default(),
                if action == "delete" { "/deleted" } else { "" },
            ),
            revision: object.revision(),
            found_late: false,
        }
    }
}

fn key<K: Watched>(object: &K) -> String {
    format!(
        "{}/{}",
        object.namespace().unwrap_or_default(),
        object.name_any()
    )
}

/// When the change happened: the deletion time for a delete, otherwise the
/// latest managed-field update, which the API server stamps on each write.
fn occurred_at<K: Watched>(object: &K, action: &str, now: OffsetDateTime) -> OffsetDateTime {
    let meta = object.meta();
    let stamped = if action == "delete" {
        meta.deletion_timestamp.as_ref().map(|t| t.0)
    } else {
        meta.managed_fields
            .iter()
            .flatten()
            .filter_map(|field| field.time.as_ref().map(|t| t.0))
            .max()
    };
    stamped
        .and_then(|t| OffsetDateTime::from_unix_timestamp(t.as_second()).ok())
        .unwrap_or(now)
}

/// How risky a kind of change is, by rule.
fn risk(kind: Kind) -> Risk {
    let value = match kind {
        Kind::Scale => 10,
        Kind::Deploy => 40,
        Kind::Config | Kind::Infra => 50,
        Kind::Network => 60,
        Kind::Iam | Kind::Secret => 80,
    };
    Risk::try_from(value).expect("risk rules stay within 0 to 100")
}

/// Watches every object of one type and queues its changes until the
/// process stops. The watcher relists after errors with its own backoff.
pub async fn run<K: Watched>(client: Client, cluster: Arc<str>, hasher: Hasher, buffer: Buffer) {
    let mut tracker = Tracker::<K>::new(cluster, hasher);
    let kind = K::kind(&()).into_owned();
    let mut events = watcher(Api::<K>::all(client), watcher::Config::default())
        .default_backoff()
        .boxed();
    while let Some(event) = events.next().await {
        match event {
            Ok(event) => {
                if matches!(event, watcher::Event::InitDone) {
                    tracing::info!(kind, "listed");
                }
                if let Some(change) = tracker.on_event(event, OffsetDateTime::now_utc()) {
                    tracing::debug!(kind, summary = change.summary, "change");
                    buffer.push(change);
                }
            }
            Err(err) => tracing::warn!(kind, error = %err, "watch failed; retrying"),
        }
    }
}

#[cfg(test)]
mod tests {
    use k8s_openapi::{
        api::{apps::v1::Deployment, core::v1::ConfigMap},
        apimachinery::pkg::apis::meta::v1::{ManagedFieldsEntry, Time},
    };
    use kube::runtime::watcher::Event;
    use time::macros::datetime;

    use super::*;
    use crate::{
        configmap::tests::{configmap, hasher},
        object::tests::deployment,
    };

    const NOW: OffsetDateTime = datetime!(2026-12-30 02:00 UTC);

    fn named(mut d: Deployment, rv: &str) -> Deployment {
        d.metadata.name = Some("payments".into());
        d.metadata.namespace = Some("shop".into());
        d.metadata.resource_version = Some(rv.into());
        d.metadata.labels = Some([(SERVICE_LABEL.to_owned(), "payments".to_owned())].into());
        d
    }

    fn listed(objects: Vec<Deployment>) -> Tracker<Deployment> {
        let mut tracker = Tracker::new("kind".into(), hasher());
        assert!(tracker.on_event(Event::Init, NOW).is_none());
        for object in objects {
            assert!(tracker.on_event(Event::InitApply(object), NOW).is_none());
        }
        assert!(tracker.on_event(Event::InitDone, NOW).is_none());
        tracker
    }

    #[test]
    fn initial_list_records_baseline_without_changes() {
        let mut tracker = listed(vec![named(deployment("payments:1.42", 3), "1")]);
        // The same spec again is not a change.
        assert!(
            tracker
                .on_event(
                    Event::Apply(named(deployment("payments:1.42", 3), "2")),
                    NOW
                )
                .is_none()
        );
    }

    #[test]
    fn status_only_update_is_ignored() {
        let mut tracker = listed(vec![named(deployment("payments:1.42", 3), "1")]);
        let mut updated = named(deployment("payments:1.42", 3), "2");
        updated.status = Some(k8s_openapi::api::apps::v1::DeploymentStatus {
            ready_replicas: Some(1),
            ..Default::default()
        });
        assert!(tracker.on_event(Event::Apply(updated), NOW).is_none());
    }

    #[test]
    fn image_update_emits_deploy_change() {
        let mut tracker = listed(vec![named(deployment("payments:1.42", 3), "1")]);
        let change = tracker
            .on_event(
                Event::Apply(named(deployment("payments:1.43", 3), "2")),
                NOW,
            )
            .unwrap();
        assert_eq!(change.kind, Kind::Deploy);
        assert_eq!(change.action, "update");
        assert_eq!(change.actor, "unknown");
        assert_eq!(
            change.summary,
            "Deployment shop/payments: image payments:1.42 → payments:1.43"
        );
        assert_eq!(change.service.as_deref(), Some("payments"));
        assert_eq!(change.raw_ref, "k8s:kind/Deployment/shop/payments/2");
        assert_eq!(change.target.cluster.as_deref(), Some("kind"));
        assert!(change.diff.is_some());
    }

    #[test]
    fn delete_emits_delete_change() {
        let mut tracker = listed(vec![named(deployment("payments:1.42", 3), "1")]);
        let change = tracker
            .on_event(
                Event::Delete(named(deployment("payments:1.42", 3), "2")),
                NOW,
            )
            .unwrap();
        assert_eq!(change.action, "delete");
        assert_eq!(change.summary, "Deployment shop/payments: deleted");
        assert!(change.diff.is_none());
        assert!(change.raw_ref.ends_with("/deleted"));
    }

    #[test]
    fn occurred_at_uses_latest_managed_field_time() {
        let mut tracker = listed(vec![named(deployment("payments:1.42", 3), "1")]);
        let mut updated = named(deployment("payments:1.43", 3), "2");
        let at = |s: &str| ManagedFieldsEntry {
            time: Some(Time(s.parse().unwrap())),
            ..ManagedFieldsEntry::default()
        };
        updated.metadata.managed_fields =
            Some(vec![at("2026-12-30T01:50:00Z"), at("2026-12-30T01:58:30Z")]);
        let change = tracker.on_event(Event::Apply(updated), NOW).unwrap();
        assert_eq!(change.occurred_at, datetime!(2026-12-30 01:58:30 UTC));
    }

    #[test]
    fn configmap_change_carries_no_values() {
        let mut tracker = Tracker::<ConfigMap>::new("kind".into(), hasher());
        let mut old = configmap(&[("password", "hunter2hunter2")]);
        old.metadata.name = Some("app".into());
        tracker.on_event(Event::InitApply(old), NOW);
        tracker.on_event(Event::InitDone, NOW);
        let mut new = configmap(&[("password", "correct-horse")]);
        new.metadata.name = Some("app".into());
        let change = tracker.on_event(Event::Apply(new), NOW).unwrap();
        let json = serde_json::to_string(&change).unwrap();
        assert!(
            !json.contains("hunter2") && !json.contains("correct-horse"),
            "{json}"
        );
        assert_eq!(change.kind, Kind::Config);
    }
}
