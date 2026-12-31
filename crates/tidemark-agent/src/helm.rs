//! Helm releases and what their values changed, from Helm's release Secrets.
//!
//! Helm keeps each revision of a release in a Secret of type
//! `helm.sh/release.v1`, and its values there can hold credentials. The agent
//! reads only those Secrets, only in the namespaces `--helm-namespaces`
//! names, and the chart grants that read only when the namespaces are set.
//! A revision's own values are hashed leaf by leaf as soon as they are
//! decoded, and the diff it sends names the paths that changed without any
//! value or hash, as `ConfigMap` diffs do. The chart's name and version are
//! the one part shown as they are.
//!
//! While a revision deploys, [`Syncs`] remembers it as `helm:<namespace>/<name>`,
//! so a workload change Helm wrote during it carries the same `helm-release:`
//! revision and joins it. Helm's annotations on the workload name the release.

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    io::Read,
    sync::Arc,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::read::GzDecoder;
use futures_util::StreamExt;
use k8s_openapi::{api::core::v1::Secret, apimachinery::pkg::apis::meta::v1::ObjectMeta};
use kube::{
    Api, ResourceExt,
    runtime::{WatchStreamExt, watcher},
};
use serde::{
    Deserialize, Deserializer,
    de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Value, json, value::RawValue};
use tidemark_core::{Collector, IncomingChange, Kind, Source, Target};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    argocd::{Run, Syncs},
    configmap::Hasher,
    diff,
    watch::key_safe,
};

/// The Secret type Helm 3 stores releases as.
const RELEASE_TYPE: &str = "helm.sh/release.v1";
/// The annotations Helm puts on every object a release installs.
const NAME_ANNOTATION: &str = "meta.helm.sh/release-name";
const NAMESPACE_ANNOTATION: &str = "meta.helm.sh/release-namespace";
/// Most bytes one release may decompress to, so a crafted Secret can't
/// fill the agent's memory. Kubernetes caps a Secret at 1 MiB.
const MAX_RELEASE_BYTES: u64 = 32 << 20;

/// Most values nodes, and bytes of their paths, kept as a hash per leaf.
/// Past either a release's values are kept as one hash, so a huge values
/// tree can't fill the agent's memory or the diff. They are counted while
/// reading the text, before any tree is built: a tree of small values takes
/// many times its text in memory.
const MAX_NODES: usize = 10_000;
const MAX_PATH_BYTES: usize = 1 << 20;
/// Release Secrets per page of the first list. Each can be 1 MiB, so the
/// default of 500 could take far more memory than the agent is given.
const LIST_PAGE_SIZE: u32 = 16;
/// Largest diff sent as it is; a larger one says only that values changed.
const MAX_DIFF_BYTES: usize = 256 << 10;

/// What a decoded release says that this reads. Everything else in it, the
/// chart's templates and default values and the rendered manifest included,
/// is skipped while parsing.
#[derive(Deserialize)]
struct Release<'a> {
    name: String,
    namespace: String,
    version: u32,
    #[serde(default)]
    info: Info,
    chart: Option<Chart>,
    /// The values given at install or upgrade, without the chart's defaults,
    /// as their text: a tree is built only once they are known to be small.
    #[serde(borrow)]
    config: Option<&'a RawValue>,
}

#[derive(Default, Deserialize)]
struct Info {
    #[serde(default)]
    status: String,
    last_deployed: Option<String>,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize)]
struct Chart {
    metadata: Option<Metadata>,
}

#[derive(Deserialize)]
struct Metadata {
    name: Option<String>,
    version: Option<String>,
}

/// One revision as the agent keeps it: its values only as hashes.
struct Revision {
    status: String,
    /// When Helm started deploying it.
    deployed: Option<OffsetDateTime>,
    description: String,
    /// `<name>-<version>`, as `helm list` shows it.
    chart: Option<String>,
    values: Value,
}

impl Revision {
    fn finished(&self) -> bool {
        matches!(self.status.as_str(), "deployed" | "failed" | "superseded")
    }
}

/// The `helm:` name a release's deploys are kept under, from the annotations
/// Helm puts on what it installs.
pub fn released_by(meta: &ObjectMeta) -> Option<String> {
    let annotations = meta.annotations.as_ref()?;
    let name = annotations.get(NAME_ANNOTATION).filter(|n| !n.is_empty())?;
    let namespace = annotations
        .get(NAMESPACE_ANNOTATION)
        .filter(|n| !n.is_empty())?;
    Some(format!("helm:{namespace}/{name}"))
}

pub struct Tracker {
    cluster: Arc<str>,
    hasher: Hasher,
    offline_since: Option<OffsetDateTime>,
    syncs: Syncs,
    /// Whether the first list has finished.
    listed: bool,
    /// Each release's revisions, by namespace and name, then version.
    releases: HashMap<String, BTreeMap<u32, Revision>>,
}

impl Tracker {
    pub fn new(
        cluster: Arc<str>,
        hasher: Hasher,
        offline_since: Option<OffsetDateTime>,
        syncs: Syncs,
    ) -> Self {
        Self {
            cluster,
            hasher,
            offline_since,
            syncs,
            listed: false,
            releases: HashMap::new(),
        }
    }

    /// Keeps a revision, and returns it when it has just finished deploying.
    fn seen(&mut self, secret: &Secret, now: OffsetDateTime) -> Option<(String, u32)> {
        let json = decode(secret)?;
        let release: Release = serde_json::from_slice(&json).ok()?;
        // Anyone who can write a Secret here can write any release into it,
        // so it must name the namespace and object that hold it.
        let namespace = secret.namespace()?;
        let held = format!("sh.helm.release.v1.{}.v{}", release.name, release.version);
        if release.namespace != namespace || secret.metadata.name.as_deref() != Some(held.as_str())
        {
            tracing::warn!(
                namespace,
                secret = secret.name_any(),
                "ignoring a Helm release Secret whose release names another place"
            );
            return None;
        }
        let key = format!("{namespace}/{}", release.name);
        let version = release.version;
        let revision = Revision {
            status: release.info.status,
            deployed: time(release.info.last_deployed.as_deref()),
            description: release.info.description,
            chart: release
                .chart
                .and_then(|c| c.metadata)
                .and_then(|m| Some(format!("{}-{}", m.name?, m.version?))),
            values: match release.config {
                None => self.hasher.hash_leaves(&Value::Null),
                Some(config) => match small_enough(config)
                    .then(|| serde_json::from_str::<Value>(config.get()).ok())
                    .flatten()
                {
                    Some(config) => self.hasher.hash_leaves(&config),
                    // Too many to keep a hash each; the diff says only that
                    // the values changed.
                    None => Value::String(self.hasher.hash("", config.get().as_bytes())),
                },
            },
        };
        let started = revision.deployed.unwrap_or(now);
        let pending = revision.status.starts_with("pending-");
        let finished = matches!(revision.status.as_str(), "deployed" | "failed");
        let revisions = self.releases.entry(key.clone()).or_default();
        let known = revisions.get(&version).is_some_and(Revision::finished);
        revisions.insert(version, revision);

        if pending {
            let run = self.run(&key, version, started, None);
            self.syncs.record([format!("helm:{key}")], Some(&run));
        }
        if !finished || known {
            return None;
        }
        if self.listed {
            let run = self.run(&key, version, started, Some(now));
            self.syncs.record([format!("helm:{key}")], Some(&run));
        }
        Some((key, version))
    }

    fn change(&self, key: &str, version: u32, found_late: bool) -> Option<IncomingChange> {
        let revisions = self.releases.get(key)?;
        let revision = revisions.get(&version)?;
        let previous = revisions.range(..version).next_back().map(|(_, r)| r);
        let (namespace, name) = key.split_once('/')?;
        let at = revision.deployed.unwrap_or_else(OffsetDateTime::now_utc);
        let failed = revision.status == "failed";
        let (action, done, doing) = if version == 1 {
            ("install", "Installed", "Install")
        } else if revision.description.starts_with("Rollback") {
            ("rollback", "Rolled back", "Rollback")
        } else {
            ("upgrade", "Upgraded", "Upgrade")
        };
        let chart = revision
            .chart
            .as_deref()
            .map(|c| format!(" ({c})"))
            .unwrap_or_default();
        Some(IncomingChange {
            occurred_at: at,
            source: Source::Helm,
            kind: Kind::Deploy,
            action: action.to_owned(),
            // A release records no one; the audit log may name who wrote it.
            actor: "unknown".to_owned(),
            target: Target {
                cluster: Some(self.cluster.to_string()),
                namespace: Some(namespace.to_owned()),
                resource_type: Some("Release".to_owned()),
                name: Some(name.to_owned()),
                ..Target::default()
            },
            service: None,
            summary: if failed {
                format!("{doing} of {name} to revision {version}{chart} failed")
            } else {
                format!("{done} {name} to revision {version}{chart}")
            },
            diff: values_diff(previous, revision, version).map(|ops| {
                let ops = Value::Array(ops);
                // So the deploy is always reported, however its paths grew.
                if ops.to_string().len() > MAX_DIFF_BYTES {
                    json!([{"op": "replace", "path": "/values", "value": "changed"}])
                } else {
                    ops
                }
            }),
            risk: Kind::Deploy.risk(),
            links: Vec::new(),
            raw_ref: format!(
                "helm:{}/{}",
                self.cluster,
                key_safe(&format!("{key}/{version}/{}", at.unix_timestamp()))
            ),
            revisions: vec![self.run(key, version, at, None).revision],
            found_late,
        })
    }

    fn run(
        &self,
        key: &str,
        version: u32,
        started: OffsetDateTime,
        finished: Option<OffsetDateTime>,
    ) -> Run {
        Run {
            revision: format!(
                "helm-release:{}/{}",
                self.cluster,
                key_safe(&format!("{key}/{version}/{}", started.unix_timestamp()))
            ),
            started,
            finished,
        }
    }

    /// Revisions that finished while the agent was away, oldest first, once
    /// the first list has every revision to diff against.
    fn found_late(&self) -> Vec<IncomingChange> {
        let Some(since) = self.offline_since else {
            return Vec::new();
        };
        let mut found: Vec<IncomingChange> = self
            .releases
            .iter()
            .flat_map(|(key, revisions)| {
                revisions
                    .iter()
                    .filter(|(_, r)| r.finished() && r.deployed.is_some_and(|at| at > since))
                    .filter_map(|(version, _)| self.change(key, *version, true))
            })
            .collect();
        found.sort_by_key(|c| c.occurred_at);
        found
    }
}

/// What changed from the previous revision: the chart as it is, and the
/// values as paths only. An install diffs against nothing; a revision whose
/// predecessor Helm no longer keeps has no diff.
fn values_diff(
    previous: Option<&Revision>,
    revision: &Revision,
    version: u32,
) -> Option<Vec<Value>> {
    let (chart, values) = match previous {
        Some(previous) => (
            json!({"chart": previous.chart}),
            json!({"values": previous.values}),
        ),
        None if version == 1 => (json!({}), json!({"values": {}})),
        None => return None,
    };
    let mut ops = diff::patch(&chart, &json!({"chart": revision.chart}));
    ops.extend(diff::without_values(diff::patch(
        &values,
        &json!({"values": revision.values}),
    )));
    Some(ops)
}

impl Collector for Tracker {
    type Record = watcher::Event<Secret>;
    const SOURCE: Source = Source::Helm;

    fn collect(&mut self, event: Self::Record, now: OffsetDateTime) -> Vec<IncomingChange> {
        match event {
            watcher::Event::Init => Vec::new(),
            watcher::Event::InitApply(secret) => {
                self.seen(&secret, now);
                Vec::new()
            }
            watcher::Event::InitDone => {
                self.listed = true;
                self.found_late()
            }
            watcher::Event::Apply(secret) => match self.seen(&secret, now) {
                Some((key, version)) => self.change(&key, version, false).into_iter().collect(),
                None => Vec::new(),
            },
            watcher::Event::Delete(secret) => {
                // Helm drops old revisions past its history limit, and all of
                // them on uninstall.
                if let Some((key, version)) = name_and_version(&secret)
                    && let Some(revisions) = self.releases.get_mut(&key)
                {
                    revisions.remove(&version);
                    if revisions.is_empty() {
                        self.releases.remove(&key);
                        self.syncs.record([format!("helm:{key}")], None);
                    }
                }
                Vec::new()
            }
        }
    }
}

/// The JSON of the release a Secret holds: Kubernetes' base64 is undone by
/// the client, and Helm adds its own base64 around gzipped JSON.
fn decode(secret: &Secret) -> Option<Vec<u8>> {
    if secret.type_.as_deref() != Some(RELEASE_TYPE) {
        return None;
    }
    let data = secret.data.as_ref()?.get("release")?;
    let bytes = STANDARD.decode(&data.0).ok()?;
    let json = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut json = Vec::new();
        GzDecoder::new(bytes.as_slice())
            .take(MAX_RELEASE_BYTES)
            .read_to_end(&mut json)
            .ok()?;
        json
    } else {
        bytes
    };
    Some(json)
}

/// A release Secret's release and version, from the labels Helm gives it.
fn name_and_version(secret: &Secret) -> Option<(String, u32)> {
    let labels = secret.labels();
    let name = labels.get("name")?;
    let version = labels.get("version")?.parse().ok()?;
    Some((format!("{}/{name}", secret.namespace()?), version))
}

/// Whether values are small enough to keep a hash per leaf: at most
/// [`MAX_NODES`] objects, lists and leaves, whose paths take at most
/// [`MAX_PATH_BYTES`] in all. Reads the text and stops once either is passed.
fn small_enough(config: &RawValue) -> bool {
    small_text(config.get())
}

fn small_text(config: &str) -> bool {
    let mut budget = Budget::default();
    let mut reader = serde_json::Deserializer::from_str(config);
    Counter {
        budget: &mut budget,
        path: 0,
    }
    .deserialize(&mut reader)
    .is_ok()
}

#[derive(Default)]
struct Budget {
    nodes: usize,
    path_bytes: usize,
}

/// Counts one node and everything under it, keeping nothing. `path` is the
/// most bytes its path can take.
struct Counter<'b> {
    budget: &'b mut Budget,
    path: usize,
}

impl Counter<'_> {
    fn child(&mut self, segment: usize) -> Counter<'_> {
        Counter {
            budget: self.budget,
            path: self.path + 1 + segment,
        }
    }
}

impl<'de> DeserializeSeed<'de> for Counter<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, reader: D) -> Result<(), D::Error> {
        self.budget.nodes += 1;
        self.budget.path_bytes += self.path;
        if self.budget.nodes > MAX_NODES || self.budget.path_bytes > MAX_PATH_BYTES {
            return Err(de::Error::custom("too many values"));
        }
        reader.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Counter<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("JSON")
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut items: A) -> Result<(), A::Error> {
        let mut index = 0_usize;
        while items
            .next_element_seed(self.child(index.to_string().len()))?
            .is_some()
        {
            index += 1;
        }
        Ok(())
    }

    // A segment is `/` and the key, which JSON can write six times as long
    // (`\u0001` for each control byte).
    fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key_seed(KeyLength)? {
            map.next_value_seed(self.child(6 * key))?;
        }
        Ok(())
    }
}

/// A key's length, without keeping it.
struct KeyLength;

impl<'de> DeserializeSeed<'de> for KeyLength {
    type Value = usize;

    fn deserialize<D: Deserializer<'de>>(self, reader: D) -> Result<usize, D::Error> {
        reader.deserialize_str(self)
    }
}

impl Visitor<'_> for KeyLength {
    type Value = usize;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a key")
    }

    fn visit_str<E: de::Error>(self, key: &str) -> Result<usize, E> {
        // serde_json's `Value` reads the string under such a key as JSON,
        // which this count would not see. serde_json refuses the key in raw
        // values too, but the cap shouldn't rest on that.
        if key.starts_with("$serde_json::private::") {
            return Err(E::custom("serde_json's private key"));
        }
        Ok(key.len())
    }
}

fn time(text: Option<&str>) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text?, &Rfc3339).ok()
}

/// Watches the release Secrets in one namespace and queues their deploys
/// until the process stops. Only Secrets of Helm's type are listed.
pub async fn run(namespace: String, w: crate::Watch) {
    let mut tracker = Tracker::new(w.cluster, w.hasher, w.offline_since, w.syncs);
    let buffer = w.buffer;
    let client = w.client;
    let api = Api::<Secret>::namespaced(client, &namespace);
    let config = watcher::Config::default()
        .fields(&format!("type={RELEASE_TYPE}"))
        .page_size(LIST_PAGE_SIZE);
    let mut events = watcher(api, config).default_backoff().boxed();
    while let Some(event) = events.next().await {
        match event {
            Ok(event) => {
                if matches!(event, watcher::Event::InitDone) {
                    tracing::info!(kind = "Helm release", namespace, "listed");
                }
                for change in tracker.collect(event, OffsetDateTime::now_utc()) {
                    tracing::debug!(summary = change.summary, "release");
                    buffer.push(change);
                }
            }
            Err(err) => {
                tracing::warn!(kind = "Helm release", namespace, error = %err, "watch failed; retrying");
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{collections::BTreeMap, io::Write};

    use flate2::{Compression, write::GzEncoder};
    use k8s_openapi::ByteString;
    use kube::runtime::watcher::Event;
    use time::macros::datetime;

    use super::*;
    use crate::configmap::tests::hasher;

    const NOW: OffsetDateTime = datetime!(2026-12-31 12:00 UTC);

    /// A release Secret as Helm writes it.
    pub(crate) fn secret(version: u32, status: &str, config: &Value) -> Secret {
        let release = json!({
            "name": "payments",
            "namespace": "shop",
            "version": version,
            "info": {
                "status": status,
                "last_deployed": format!("2026-12-31T11:5{version}:00Z"),
                "description": if version == 1 { "Install complete" } else { "Upgrade complete" },
            },
            "chart": {"metadata": {"name": "payments", "version": format!("1.{version}.0")}, "values": {"defaultPassword": "chart-default"}},
            "config": config,
            "manifest": "apiVersion: v1\nkind: Secret\ndata:\n  password: c2VjcmV0",
        });
        holding(version, &release.to_string())
    }

    /// A release Secret holding `release`, a release's JSON.
    fn holding(version: u32, release: &str) -> Secret {
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(release.as_bytes()).unwrap();
        let encoded = STANDARD.encode(gz.finish().unwrap());
        let mut secret = Secret {
            type_: Some(RELEASE_TYPE.to_owned()),
            data: Some(BTreeMap::from([(
                "release".to_owned(),
                ByteString(encoded.into_bytes()),
            )])),
            ..Secret::default()
        };
        secret.metadata.name = Some(format!("sh.helm.release.v1.payments.v{version}"));
        secret.metadata.namespace = Some("shop".to_owned());
        secret.metadata.labels = Some(BTreeMap::from([
            ("name".to_owned(), "payments".to_owned()),
            ("owner".to_owned(), "helm".to_owned()),
            ("version".to_owned(), version.to_string()),
        ]));
        secret
    }

    fn values(password: &str, replicas: u32) -> Value {
        json!({"db": {"password": password}, "replicas": replicas})
    }

    pub(crate) fn listed(syncs: &Syncs) -> Tracker {
        let mut tracker = Tracker::new("prod".into(), hasher(), None, syncs.clone());
        let first = secret(1, "deployed", &values("hunter2hunter2", 2));
        assert!(tracker.collect(Event::InitApply(first), NOW).is_empty());
        assert!(tracker.collect(Event::InitDone, NOW).is_empty());
        tracker
    }

    #[test]
    fn an_upgrade_shows_which_values_changed_and_none_of_them() {
        let mut tracker = listed(&Syncs::default());
        let next = values("correct-horse", 2);
        assert!(
            tracker
                .collect(Event::Apply(secret(2, "pending-upgrade", &next)), NOW)
                .is_empty()
        );
        let [change] = tracker
            .collect(Event::Apply(secret(2, "deployed", &next)), NOW)
            .try_into()
            .unwrap();
        assert_eq!(change.source, Source::Helm);
        assert_eq!(change.action, "upgrade");
        assert_eq!(change.actor, "unknown");
        assert_eq!(
            change.summary,
            "Upgraded payments to revision 2 (payments-1.2.0)"
        );
        assert_eq!(change.occurred_at, datetime!(2026-12-31 11:52 UTC));
        assert_eq!(change.target.namespace.as_deref(), Some("shop"));
        assert_eq!(change.raw_ref, "helm:prod/shop/payments/2/1798717920");
        assert_eq!(
            change.revisions,
            ["helm-release:prod/shop/payments/2/1798717920"]
        );
        assert_eq!(
            change.diff,
            Some(json!([
                {"op": "test", "path": "/chart", "value": "payments-1.1.0"},
                {"op": "replace", "path": "/chart", "value": "payments-1.2.0"},
                {"op": "replace", "path": "/values/db/password", "value": "changed"},
            ]))
        );
        let text = serde_json::to_string(&change).unwrap();
        for secret in [
            "hunter2",
            "correct-horse",
            "chart-default",
            "c2VjcmV0",
            "hmac-sha256",
        ] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        // Helm marking the old revision superseded isn't news.
        assert!(
            tracker
                .collect(
                    Event::Apply(secret(1, "superseded", &values("hunter2hunter2", 2))),
                    NOW
                )
                .is_empty()
        );
        // Nor is seeing the deployed revision again after a relist.
        assert!(
            tracker
                .collect(Event::Apply(secret(2, "deployed", &next)), NOW)
                .is_empty()
        );
    }

    #[test]
    fn a_failed_upgrade_and_an_install_say_so() {
        let mut tracker = listed(&Syncs::default());
        let [change] = tracker
            .collect(
                Event::Apply(secret(2, "failed", &values("hunter2hunter2", 3))),
                NOW,
            )
            .try_into()
            .unwrap();
        assert_eq!(
            change.summary,
            "Upgrade of payments to revision 2 (payments-1.2.0) failed"
        );

        let mut tracker = Tracker::new("prod".into(), hasher(), None, Syncs::default());
        tracker.collect(Event::InitDone, NOW);
        let [change] = tracker
            .collect(
                Event::Apply(secret(1, "deployed", &values("hunter2hunter2", 2))),
                NOW,
            )
            .try_into()
            .unwrap();
        assert_eq!(change.action, "install");
        let diff = change.diff.unwrap();
        assert!(
            diff.as_array()
                .unwrap()
                .contains(&json!({"op": "add", "path": "/values/db", "value": "changed"})),
            "{diff}"
        );
        assert!(!diff.to_string().contains("hunter2"));
    }

    #[test]
    fn first_list_reports_only_revisions_deployed_while_the_agent_was_away() {
        let away = datetime!(2026-12-31 11:51:30 UTC);
        let mut tracker = Tracker::new("prod".into(), hasher(), Some(away), Syncs::default());
        for secret in [
            secret(2, "deployed", &values("correct-horse", 2)),
            secret(1, "superseded", &values("hunter2hunter2", 2)),
        ] {
            assert!(tracker.collect(Event::InitApply(secret), NOW).is_empty());
        }
        let [change] = tracker.collect(Event::InitDone, NOW).try_into().unwrap();
        assert!(change.found_late);
        assert_eq!(change.raw_ref, "helm:prod/shop/payments/2/1798717920");
        // Diffed against revision 1, listed after it.
        assert_eq!(change.diff.unwrap().as_array().unwrap().len(), 3);
    }

    #[test]
    fn other_secrets_are_never_decoded() {
        let mut other = secret(1, "deployed", &values("hunter2hunter2", 2));
        other.type_ = Some("Opaque".to_owned());
        let mut tracker = Tracker::new("prod".into(), hasher(), None, Syncs::default());
        tracker.collect(Event::InitDone, NOW);
        assert!(tracker.collect(Event::Apply(other), NOW).is_empty());
        assert!(tracker.releases.is_empty());
    }

    #[test]
    fn a_release_naming_another_namespace_or_object_is_ignored() {
        let mut tracker = Tracker::new("prod".into(), hasher(), None, Syncs::default());
        tracker.collect(Event::InitDone, NOW);
        let mut moved = secret(1, "deployed", &values("x", 2));
        moved.metadata.namespace = Some("other".to_owned());
        assert!(tracker.collect(Event::Apply(moved), NOW).is_empty());
        let mut renamed = secret(1, "deployed", &values("x", 2));
        renamed.metadata.name = Some("sh.helm.release.v1.search.v1".to_owned());
        assert!(tracker.collect(Event::Apply(renamed), NOW).is_empty());
        assert!(tracker.releases.is_empty());
    }

    #[test]
    fn a_reinstall_is_a_new_change() {
        let mut tracker = Tracker::new("prod".into(), hasher(), None, Syncs::default());
        tracker.collect(Event::InitDone, NOW);
        let first = tracker
            .collect(Event::Apply(secret(1, "deployed", &values("x", 2))), NOW)
            .pop()
            .unwrap();
        tracker.collect(Event::Delete(secret(1, "deployed", &json!({}))), NOW);
        let mut again = secret(1, "deployed", &values("x", 2));
        let mut release: Value = {
            let data = &again.data.as_ref().unwrap()["release"].0;
            let mut json = Vec::new();
            GzDecoder::new(STANDARD.decode(data).unwrap().as_slice())
                .read_to_end(&mut json)
                .unwrap();
            serde_json::from_slice(&json).unwrap()
        };
        release["info"]["last_deployed"] = json!("2026-12-31T11:59:30Z");
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(release.to_string().as_bytes()).unwrap();
        again.data.as_mut().unwrap().insert(
            "release".to_owned(),
            ByteString(STANDARD.encode(gz.finish().unwrap()).into_bytes()),
        );
        let second = tracker.collect(Event::Apply(again), NOW).pop().unwrap();
        assert_ne!(first.raw_ref, second.raw_ref);
    }

    fn small(values: &Value) -> bool {
        small_enough(&RawValue::from_string(values.to_string()).unwrap())
    }

    #[test]
    fn huge_values_are_kept_as_one_hash() {
        let many: Vec<u32> = (0..20_000).collect();
        assert!(!small(&json!({ "a": many })));
        assert!(small(&values("x", 2)));
        // Empty containers count, and so do long paths.
        assert!(!small(&json!({ "a": vec![json!({}); 20_000] })));
        let long = "k".repeat(1 << 16);
        let mut deep = json!(1);
        for _ in 0..20 {
            deep = json!({ long.clone(): deep });
        }
        assert!(!small(&deep));
        // serde_json's `Value` parses the string under its private key as
        // JSON, which the count would not see. Its reader refuses the key
        // in a release, escaped or not, and so does the count.
        let hidden = format!(
            r#"{{"\u0024serde_json::private::RawValue": "[{}0]"}}"#,
            "0,".repeat(20_000)
        );
        assert!(serde_json::from_str::<Value>(&hidden).unwrap().is_array());
        assert!(RawValue::from_string(hidden.clone()).is_err());
        assert!(!small_text(&hidden));
        assert!(small(&json!({ "$serde_json": 1 })));
        // Control characters count at their escaped size.
        let control = "\u{1}".repeat(1 << 16);
        assert!(!small(&json!({ control.clone(): { control: 1 } })));
        let mut tracker = listed(&Syncs::default());
        let change = tracker
            .collect(
                Event::Apply(secret(2, "deployed", &json!({ "a": many }))),
                NOW,
            )
            .pop()
            .unwrap();
        let diff = change.diff.unwrap().to_string();
        assert!(diff.contains("/values"), "{diff}");
        assert!(!diff.contains("hmac-sha256"), "{diff}");
    }

    #[test]
    fn uninstalling_forgets_the_release() {
        let syncs = Syncs::default();
        let mut tracker = listed(&syncs);
        tracker.collect(
            Event::Apply(secret(2, "pending-upgrade", &values("x", 2))),
            NOW,
        );
        for version in [1, 2] {
            tracker.collect(Event::Delete(secret(version, "deployed", &json!({}))), NOW);
        }
        assert!(tracker.releases.is_empty());
    }

    /// A release Secret is at most 1 MiB, but its gzip can hold 32 MiB of
    /// values text, which as a tree would take several hundred MiB.
    #[test]
    fn dense_values_are_counted_without_building_them() {
        let release = secret(2, "deployed", &json!("CONFIG"));
        let json = String::from_utf8(decode(&release).unwrap()).unwrap();
        let (before, after) = json.split_once("\"CONFIG\"").unwrap();
        // Written straight into the gzip, so the test itself stays small.
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(before.as_bytes()).unwrap();
        gz.write_all(b"[").unwrap();
        let zeros = "0,".repeat(1 << 16);
        let size = usize::try_from(MAX_RELEASE_BYTES).unwrap();
        for _ in 0..(size - 1024) / zeros.len() {
            gz.write_all(zeros.as_bytes()).unwrap();
        }
        gz.write_all(b"0]").unwrap();
        gz.write_all(after.as_bytes()).unwrap();
        let encoded = STANDARD.encode(gz.finish().unwrap());
        assert!(encoded.len() < 1 << 20);
        let mut held = release;
        held.data
            .as_mut()
            .unwrap()
            .insert("release".to_owned(), ByteString(encoded.into_bytes()));

        let mut tracker = listed(&Syncs::default());
        let change = tracker.collect(Event::Apply(held), NOW).pop().unwrap();
        let diff = change.diff.unwrap().to_string();
        assert!(diff.contains("/values"), "{diff}");
        let kept = &tracker.releases["shop/payments"][&2].values;
        assert!(kept.as_str().unwrap().starts_with("hmac-sha256:"), "{kept}");
    }
}
