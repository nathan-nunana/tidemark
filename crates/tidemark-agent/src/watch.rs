//! One watcher per type. The first list records a baseline; after that, any
//! difference in the compared part of an object becomes a change.
//!
//! Changes made while the agent couldn't see them are reported as found
//! late. After a restart, the first list reports objects written since the
//! server last heard from this agent, without a diff, because the old spec is
//! gone. When a watch relists while the agent keeps running, the list is
//! compared with what was known, so those changes keep their diffs.

use std::{
    borrow::Cow,
    collections::HashMap,
    fmt::Write as _,
    marker::PhantomData,
    sync::{Arc, LazyLock},
};

use futures_util::StreamExt;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use kube::{
    Api, Client, ResourceExt,
    runtime::{WatchStreamExt, watcher},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tidemark_core::{Collector, IncomingChange, Redactor, Source, Target};
use time::OffsetDateTime;

use crate::{
    argocd::Syncs,
    configmap::Hasher,
    diff,
    health::Health,
    object::{Watched, summarise},
    push::Buffer,
};

/// The label Tidemark reads a change's service from.
pub const SERVICE_LABEL: &str = "app.kubernetes.io/name";

#[derive(Debug)]
pub struct Tracker<K> {
    cluster: Arc<str>,
    hasher: Hasher,
    /// When the server last heard from this agent before it started. Only
    /// the first list uses it.
    offline_since: Option<OffsetDateTime>,
    /// Whether a list has finished, so later lists are relists.
    listed: bool,
    /// What is known of each object, by namespace and name.
    known: HashMap<String, Known>,
    /// The list in progress, until `InitDone` replaces `known` with it.
    listing: Option<HashMap<String, Known>>,
    /// Argo CD's syncs, which a change Argo CD wrote joins.
    syncs: Syncs,
    _kind: PhantomData<K>,
}

/// What the tracker keeps of an object: enough to compare it, and to report
/// its deletion if a relist finds it gone.
#[derive(Debug, Clone, PartialEq)]
struct Known {
    /// The compared part of the object. `ConfigMap` values are already hashed.
    compared: Value,
    service: Option<String>,
    resource_version: Option<String>,
    uid: Option<String>,
}

impl<K: Watched> Collector for Tracker<K> {
    type Record = watcher::Event<K>;
    const SOURCE: Source = Source::Kubernetes;

    fn collect(&mut self, event: Self::Record, now: OffsetDateTime) -> Vec<IncomingChange> {
        match event {
            watcher::Event::Init => {
                self.listing = Some(HashMap::new());
                Vec::new()
            }
            watcher::Event::InitApply(object) => {
                let known = self.known_of(&object);
                let found = if self.listed {
                    self.found_on_relist(&object, &known, now)
                } else {
                    self.found_on_first_list(&object)
                };
                self.listing
                    .get_or_insert_with(HashMap::new)
                    .insert(key(&object), known);
                found.into_iter().collect()
            }
            watcher::Event::InitDone => {
                let listed = self.listing.take().unwrap_or_default();
                let mut found = Vec::new();
                if self.listed {
                    for (key, gone) in &self.known {
                        if !listed.contains_key(key) {
                            found.push(self.found_deleted(key, gone, now));
                        }
                    }
                }
                self.known = listed;
                self.listed = true;
                found
            }
            watcher::Event::Apply(object) => {
                let known = self.known_of(&object);
                let compared = known.compared.clone();
                match self.known.insert(key(&object), known) {
                    None => vec![self.change(&object, "create", None, now)],
                    Some(old) if old.compared == compared => Vec::new(),
                    Some(old) => {
                        let patch = diff::patch(&old.compared, &compared);
                        vec![self.change(&object, "update", Some(patch), now)]
                    }
                }
            }
            watcher::Event::Delete(object) => {
                self.known.remove(&key(&object));
                vec![self.change(&object, "delete", None, now)]
            }
        }
    }
}

impl<K: Watched> Tracker<K> {
    pub fn new(cluster: Arc<str>, hasher: Hasher, offline_since: Option<OffsetDateTime>) -> Self {
        Self {
            cluster,
            hasher,
            offline_since,
            listed: false,
            known: HashMap::new(),
            listing: None,
            syncs: Syncs::default(),
            _kind: PhantomData,
        }
    }

    pub fn joining(mut self, syncs: Syncs) -> Self {
        self.syncs = syncs;
        self
    }

    fn known_of(&self, object: &K) -> Known {
        Known {
            compared: object.compared(&self.hasher),
            service: object.labels().get(SERVICE_LABEL).cloned(),
            resource_version: object.resource_version(),
            uid: object.meta().uid.clone(),
        }
    }

    /// After a restart, an object written since the agent was last heard
    /// from. The old spec is gone, so there's no diff. An object with no
    /// write time is left out rather than guessed at.
    fn found_on_first_list(&self, object: &K) -> Option<IncomingChange> {
        let since = self.offline_since?;
        let written = last_write(object).filter(|t| *t > since)?;
        let created = object
            .meta()
            .creation_timestamp
            .as_ref()
            .and_then(to_offset)
            .is_some_and(|t| t > since);
        let (action, what) = if created {
            ("create", "created while the agent was offline")
        } else {
            ("update", "changed while the agent was offline")
        };
        let mut change = self.change(object, action, None, written);
        change.summary = format!("{} {}: {what}", K::kind(&()), qualified(object));
        change.occurred_at = written;
        change.found_late = true;
        Some(change)
    }

    /// On a relist, an object that differs from what was known before the
    /// watch dropped.
    fn found_on_relist(
        &self,
        object: &K,
        known: &Known,
        now: OffsetDateTime,
    ) -> Option<IncomingChange> {
        let mut change = match self.known.get(&key(object)) {
            None => self.change(object, "create", None, now),
            Some(old) if old.compared == known.compared => return None,
            Some(old) => {
                let patch = diff::patch(&old.compared, &known.compared);
                self.change(object, "update", Some(patch), now)
            }
        };
        change.found_late = true;
        Some(change)
    }

    /// On a relist, an object that was known but is no longer listed. Its
    /// deletion time is gone, so it's dated when the list finished.
    fn found_deleted(&self, key: &str, gone: &Known, now: OffsetDateTime) -> IncomingChange {
        let mut object = K::default();
        let (namespace, name) = key.split_once('/').unwrap_or(("", key));
        let meta = object.meta_mut();
        meta.namespace = Some(namespace.to_owned()).filter(|ns| !ns.is_empty());
        meta.name = Some(name.to_owned());
        meta.resource_version.clone_from(&gone.resource_version);
        meta.uid.clone_from(&gone.uid);
        meta.labels = gone
            .service
            .clone()
            .map(|service| [(SERVICE_LABEL.to_owned(), service)].into());
        let mut change = self.change(&object, "delete", None, now);
        change.found_late = true;
        change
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
        let qualified = qualified(object);
        let diff = patch.map(K::stored_diff);
        let what = match (action, &diff) {
            ("update", Some(diff)) => summarise(diff),
            _ => format!("{action}d"),
        };
        let occurred_at = occurred_at(object, action, now);
        let mut revisions = object.revisions();
        revisions.extend(self.syncs.revision_for(object.meta(), occurred_at));
        IncomingChange {
            occurred_at,
            source: Self::SOURCE,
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
            risk: kind.risk(),
            links: Vec::new(),
            raw_ref: raw_ref(
                &self.cluster,
                &resource_type,
                &qualified,
                &version(object, action),
                action == "delete",
            ),
            revisions,
            found_late: false,
        }
    }
}

/// What a change's key names the object at: its `resourceVersion`, or for a
/// delete its UID, because the audit event of a delete usually names only
/// that.
fn version<K: Watched>(object: &K, action: &str) -> String {
    let version = if action == "delete" {
        object.meta().uid.clone()
    } else {
        object.resource_version()
    };
    version.unwrap_or_default()
}

/// The key the server dedupes a Kubernetes change on. The audit reader builds
/// the same key, so an actor finds its change. `version` is the object's
/// `resourceVersion`, or its UID when `deleted`.
pub fn raw_ref(cluster: &str, kind: &str, qualified: &str, version: &str, deleted: bool) -> String {
    let suffix = if deleted { "/deleted" } else { "" };
    let qualified = key_safe(qualified);
    format!("k8s:{cluster}/{kind}/{qualified}/{version}{suffix}")
}

/// `part` as it can go in a `raw_ref`. The server refuses a `raw_ref` that
/// looks like it holds a credential, and a valid name such as `glpat-` and 20
/// letters does, so anyone allowed to name an object could hide its changes.
/// Such a part is replaced by its digest, which no credential pattern matches.
pub fn key_safe(part: &str) -> Cow<'_, str> {
    static REDACTOR: LazyLock<Redactor> = LazyLock::new(Redactor::builtin);
    if REDACTOR.check_identity("raw_ref", part).is_ok() {
        Cow::Borrowed(part)
    } else {
        Cow::Owned(format!("sha256-{}", sha256_hex(part)))
    }
}

/// Lowercase hex SHA-256 of `text`.
pub fn sha256_hex(text: &str) -> String {
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(text.as_bytes()) {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn qualified<K: Watched>(object: &K) -> String {
    let name = object.name_any();
    object
        .namespace()
        .map_or_else(|| name.clone(), |ns| format!("{ns}/{name}"))
}

fn key<K: Watched>(object: &K) -> String {
    format!(
        "{}/{}",
        object.namespace().unwrap_or_default(),
        object.name_any()
    )
}

/// When the change happened: the deletion time for a delete, otherwise the
/// object's last write.
fn occurred_at<K: Watched>(object: &K, action: &str, now: OffsetDateTime) -> OffsetDateTime {
    let stamped = if action == "delete" {
        object
            .meta()
            .deletion_timestamp
            .as_ref()
            .and_then(to_offset)
    } else {
        last_write(object)
    };
    stamped.unwrap_or(now)
}

/// The latest managed-field update outside the status subresource. The API
/// server stamps one on each write, and controllers write status constantly.
fn last_write<K: Watched>(object: &K) -> Option<OffsetDateTime> {
    object
        .meta()
        .managed_fields
        .iter()
        .flatten()
        .filter(|field| field.subresource.as_deref() != Some("status"))
        .filter_map(|field| field.time.as_ref().and_then(to_offset))
        .max()
}

fn to_offset(t: &Time) -> Option<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp(t.0.as_second()).ok()
}

/// Watches every object of one type and queues its changes until the
/// process stops. The watcher relists after errors with its own backoff.
pub async fn run<K: Watched>(
    client: Client,
    cluster: Arc<str>,
    hasher: Hasher,
    offline_since: Option<OffsetDateTime>,
    syncs: Syncs,
    buffer: Buffer,
    health: Health,
) {
    let mut tracker = Tracker::<K>::new(cluster, hasher, offline_since).joining(syncs);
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
                let now = OffsetDateTime::now_utc();
                health.observe(&event, now);
                for change in tracker.collect(event, now) {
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
    use tidemark_core::Kind;

    const NOW: OffsetDateTime = datetime!(2026-12-30 02:00 UTC);

    fn named(mut d: Deployment, rv: &str) -> Deployment {
        d.metadata.name = Some("payments".into());
        d.metadata.namespace = Some("shop".into());
        d.metadata.resource_version = Some(rv.into());
        d.metadata.uid = Some("uid-payments".into());
        d.metadata.labels = Some([(SERVICE_LABEL.to_owned(), "payments".to_owned())].into());
        d
    }

    fn listed(objects: Vec<Deployment>) -> Tracker<Deployment> {
        let mut tracker = Tracker::new("kind".into(), hasher(), None);
        assert!(list(&mut tracker, objects).is_empty());
        tracker
    }

    /// Runs one full list through the tracker and returns what it reported.
    fn list(tracker: &mut Tracker<Deployment>, objects: Vec<Deployment>) -> Vec<IncomingChange> {
        let mut found = tracker.collect(Event::Init, NOW);
        for object in objects {
            found.extend(tracker.collect(Event::InitApply(object), NOW));
        }
        found.extend(tracker.collect(Event::InitDone, NOW));
        found
    }

    fn written_at(mut d: Deployment, created: &str, written: &str) -> Deployment {
        d.metadata.creation_timestamp = Some(Time(created.parse().unwrap()));
        d.metadata.managed_fields = Some(vec![
            ManagedFieldsEntry {
                time: Some(Time(written.parse().unwrap())),
                ..ManagedFieldsEntry::default()
            },
            // Status writes are not changes, however recent.
            ManagedFieldsEntry {
                time: Some(Time("2026-12-30T01:59:59Z".parse().unwrap())),
                subresource: Some("status".into()),
                ..ManagedFieldsEntry::default()
            },
        ]);
        d
    }

    #[test]
    fn first_list_reports_objects_written_since_last_heartbeat() {
        let offline_since = datetime!(2026-12-30 01:40 UTC);
        let mut tracker = Tracker::new("kind".into(), hasher(), Some(offline_since));
        let untouched = written_at(
            named(deployment("payments:1.42", 3), "1"),
            "2026-12-01T00:00:00Z",
            "2026-12-29T00:00:00Z",
        );
        let mut changed = written_at(
            named(deployment("cart:2.0", 3), "2"),
            "2026-12-01T00:00:00Z",
            "2026-12-30T01:45:00Z",
        );
        changed.metadata.name = Some("cart".into());
        let mut created = written_at(
            named(deployment("search:1.0", 1), "3"),
            "2026-12-30T01:50:00Z",
            "2026-12-30T01:50:00Z",
        );
        created.metadata.name = Some("search".into());

        let found = list(&mut tracker, vec![untouched, changed, created]);

        let summaries: Vec<_> = found.iter().map(|c| c.summary.as_str()).collect();
        assert_eq!(
            summaries,
            [
                "Deployment shop/cart: changed while the agent was offline",
                "Deployment shop/search: created while the agent was offline",
            ]
        );
        assert!(found.iter().all(|c| c.found_late && c.diff.is_none()));
        assert_eq!(found[0].action, "update");
        assert_eq!(found[0].occurred_at, datetime!(2026-12-30 01:45 UTC));
        assert_eq!(found[1].action, "create");
        // The same object at the same version as before has the same raw_ref,
        // so a change already sent before the restart is stored once.
        assert_eq!(found[0].raw_ref, "k8s:kind/Deployment/shop/cart/2");
    }

    #[test]
    fn credential_shaped_name_is_hashed_in_raw_ref() {
        let key = raw_ref(
            "kind",
            "Secret",
            "shop/glpat-aaaaaaaaaaaaaaaaaaaaaaaa",
            "1",
            false,
        );
        assert!(key.starts_with("k8s:kind/Secret/sha256-"), "{key}");
        assert!(!key.contains("glpat"), "{key}");
        assert!(Redactor::builtin().check_identity("raw_ref", &key).is_ok());
        assert_eq!(
            raw_ref("kind", "Deployment", "shop/payments", "2", true),
            "k8s:kind/Deployment/shop/payments/2/deleted"
        );
    }

    #[test]
    fn first_list_without_previous_heartbeat_is_silent() {
        let mut tracker = Tracker::new("kind".into(), hasher(), None);
        let recent = written_at(
            named(deployment("payments:1.42", 3), "1"),
            "2026-12-30T01:50:00Z",
            "2026-12-30T01:50:00Z",
        );
        assert!(list(&mut tracker, vec![recent]).is_empty());
    }

    #[test]
    fn relist_reports_differences_as_found_late() {
        let mut cart = named(deployment("cart:1.0", 2), "1");
        cart.metadata.name = Some("cart".into());
        cart.metadata.uid = Some("uid-cart".into());
        let mut tracker = listed(vec![named(deployment("payments:1.42", 3), "1"), cart]);

        let mut search = named(deployment("search:1.0", 1), "9");
        search.metadata.name = Some("search".into());
        let found = list(
            &mut tracker,
            vec![named(deployment("payments:1.43", 3), "7"), search],
        );

        let mut summaries: Vec<_> = found
            .iter()
            .map(|c| (c.action.as_str(), c.summary.as_str()))
            .collect();
        summaries.sort_unstable();
        assert_eq!(
            summaries,
            [
                ("create", "Deployment shop/search: created"),
                ("delete", "Deployment shop/cart: deleted"),
                (
                    "update",
                    "Deployment shop/payments: image payments:1.42 → payments:1.43"
                ),
            ]
        );
        assert!(found.iter().all(|c| c.found_late));
        let update = found.iter().find(|c| c.action == "update").unwrap();
        assert!(update.diff.is_some());
        let delete = found.iter().find(|c| c.action == "delete").unwrap();
        assert_eq!(delete.occurred_at, NOW);
        assert_eq!(delete.service.as_deref(), Some("payments"));
        assert_eq!(
            delete.raw_ref,
            "k8s:kind/Deployment/shop/cart/uid-cart/deleted"
        );

        // The next list finds nothing new.
        let mut search = named(deployment("search:1.0", 1), "9");
        search.metadata.name = Some("search".into());
        assert!(
            list(
                &mut tracker,
                vec![named(deployment("payments:1.43", 3), "7"), search]
            )
            .is_empty()
        );
    }

    #[test]
    fn initial_list_records_baseline_without_changes() {
        let mut tracker = listed(vec![named(deployment("payments:1.42", 3), "1")]);
        // The same spec again is not a change.
        assert!(
            tracker
                .collect(
                    Event::Apply(named(deployment("payments:1.42", 3), "2")),
                    NOW
                )
                .is_empty()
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
        assert!(tracker.collect(Event::Apply(updated), NOW).is_empty());
    }

    #[test]
    fn image_update_emits_deploy_change() {
        let mut tracker = listed(vec![named(deployment("payments:1.42", 3), "1")]);
        let change = tracker
            .collect(
                Event::Apply(named(deployment("payments:1.43", 3), "2")),
                NOW,
            )
            .pop()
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
            .collect(
                Event::Delete(named(deployment("payments:1.42", 3), "2")),
                NOW,
            )
            .pop()
            .unwrap();
        assert_eq!(change.action, "delete");
        assert_eq!(change.summary, "Deployment shop/payments: deleted");
        assert!(change.diff.is_none());
        // Keyed by UID, the one thing a delete's audit event always names.
        assert_eq!(
            change.raw_ref,
            "k8s:kind/Deployment/shop/payments/uid-payments/deleted"
        );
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
        let change = tracker.collect(Event::Apply(updated), NOW).pop().unwrap();
        assert_eq!(change.occurred_at, datetime!(2026-12-30 01:58:30 UTC));
    }

    #[test]
    fn a_rollout_argo_cd_wrote_during_a_sync_joins_it() {
        use crate::argocd::tests as argo;

        let syncs = Syncs::default();
        let mut apps = argo::listed(&syncs);
        apps.collect(
            Event::Apply(argo::application(&argo::sync("Running", None))),
            NOW,
        );
        let mut tracker = listed(vec![named(deployment("payments:1.42", 3), "1")]).joining(syncs);

        let mut synced = named(deployment("payments:1.43", 3), "2");
        synced
            .metadata
            .labels
            .get_or_insert_default()
            .insert("app.kubernetes.io/instance".into(), "payments".into());
        synced.metadata.managed_fields = Some(vec![ManagedFieldsEntry {
            time: Some(Time("2026-12-30T11:58:20Z".parse().unwrap())),
            ..ManagedFieldsEntry::default()
        }]);
        let change = tracker.collect(Event::Apply(synced), NOW).pop().unwrap();
        assert!(
            change
                .revisions
                .contains(&"argocd-sync:prod/argocd/payments/1798631880".to_owned()),
            "{:?}",
            change.revisions
        );

        // A change made outside the sync doesn't join it.
        let mut later = named(deployment("payments:1.44", 3), "3");
        later
            .metadata
            .labels
            .get_or_insert_default()
            .insert("app.kubernetes.io/instance".into(), "payments".into());
        later.metadata.managed_fields = Some(vec![ManagedFieldsEntry {
            time: Some(Time("2026-12-30T11:57:00Z".parse().unwrap())),
            ..ManagedFieldsEntry::default()
        }]);
        let change = tracker.collect(Event::Apply(later), NOW).pop().unwrap();
        assert!(
            change
                .revisions
                .iter()
                .all(|r| !r.starts_with("argocd-sync:"))
        );
    }

    #[test]
    fn a_rollout_flux_wrote_during_a_reconcile_joins_it() {
        use crate::flux::tests as flux;

        let syncs = Syncs::default();
        let mut kustomizations = flux::listed(&syncs);
        kustomizations.collect(
            Event::Apply(flux::kustomization(&flux::reconciling(flux::SHA))),
            NOW,
        );
        let mut tracker = listed(vec![named(deployment("payments:1.42", 3), "1")]).joining(syncs);
        let applied = |image: &str, version: &str, written: &str| {
            let mut object = named(deployment(image, 3), version);
            let labels = object.metadata.labels.get_or_insert_default();
            labels.insert("kustomize.toolkit.fluxcd.io/name".into(), "payments".into());
            labels.insert(
                "kustomize.toolkit.fluxcd.io/namespace".into(),
                "flux-system".into(),
            );
            object.metadata.managed_fields = Some(vec![ManagedFieldsEntry {
                time: Some(Time(written.parse().unwrap())),
                ..ManagedFieldsEntry::default()
            }]);
            object
        };
        let joined = "flux-apply:prod/flux-system/payments/1798631880".to_owned();
        let during = applied("payments:1.43", "2", "2026-12-30T11:58:20Z");
        let change = tracker.collect(Event::Apply(during), NOW).pop().unwrap();
        assert!(change.revisions.contains(&joined), "{:?}", change.revisions);

        let before = applied("payments:1.44", "3", "2026-12-30T11:57:00Z");
        let change = tracker.collect(Event::Apply(before), NOW).pop().unwrap();
        assert!(
            !change.revisions.contains(&joined),
            "{:?}",
            change.revisions
        );
    }

    #[test]
    fn a_rollout_helm_wrote_during_an_upgrade_joins_it() {
        use crate::helm::tests as helm;

        let syncs = Syncs::default();
        let mut releases = helm::listed(&syncs);
        releases.collect(
            Event::Apply(helm::secret(2, "pending-upgrade", &serde_json::json!({}))),
            NOW,
        );
        let mut tracker = listed(vec![named(deployment("payments:1.42", 3), "1")]).joining(syncs);
        let mut upgraded = named(deployment("payments:1.43", 3), "2");
        let annotations = upgraded.metadata.annotations.get_or_insert_default();
        annotations.insert("meta.helm.sh/release-name".into(), "payments".into());
        annotations.insert("meta.helm.sh/release-namespace".into(), "shop".into());
        upgraded.metadata.managed_fields = Some(vec![ManagedFieldsEntry {
            time: Some(Time("2026-12-31T11:52:20Z".parse().unwrap())),
            ..ManagedFieldsEntry::default()
        }]);
        let change = tracker.collect(Event::Apply(upgraded), NOW).pop().unwrap();
        assert!(
            change
                .revisions
                .contains(&"helm-release:prod/shop/payments/2/1798717920".to_owned()),
            "{:?}",
            change.revisions
        );
    }

    #[test]
    fn configmap_change_carries_no_values() {
        let mut tracker = Tracker::<ConfigMap>::new("kind".into(), hasher(), None);
        let mut old = configmap(&[("password", "hunter2hunter2")]);
        old.metadata.name = Some("app".into());
        tracker.collect(Event::InitApply(old), NOW);
        tracker.collect(Event::InitDone, NOW);
        let mut new = configmap(&[("password", "correct-horse")]);
        new.metadata.name = Some("app".into());
        let change = tracker.collect(Event::Apply(new), NOW).pop().unwrap();
        let json = serde_json::to_string(&change).unwrap();
        assert!(
            !json.contains("hunter2") && !json.contains("correct-horse"),
            "{json}"
        );
        assert_eq!(change.kind, Kind::Config);
    }
}
