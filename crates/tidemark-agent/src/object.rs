//! What counts as a change for each watched type, and how it reads.

use std::fmt::{Debug, Write as _};

use k8s_openapi::{
    api::{
        apps::v1::{DaemonSet, Deployment, StatefulSet},
        autoscaling::v2::HorizontalPodAutoscaler,
        core::v1::{ConfigMap, Node, PodTemplateSpec, Service},
    },
    apimachinery::pkg::apis::meta::v1::ObjectMeta,
    serde::de::DeserializeOwned,
};
use kube::Resource;
use serde_json::Value;
use tidemark_core::{Kind, Redactor, commit_sha};

use crate::{configmap::Hasher, diff, health::Readiness};

/// How many changed fields a summary names before it says "and N more".
const SUMMARY_FIELDS: usize = 3;
/// Longest value a summary quotes; longer ones read "changed".
const SUMMARY_VALUE_CHARS: usize = 60;

pub trait Watched:
    Resource<DynamicType = ()> + Clone + Debug + Default + DeserializeOwned + Send + Sync + 'static
{
    /// The part of the object whose changes count. Status and most metadata
    /// change constantly and are left out.
    fn compared(&self, hasher: &Hasher) -> Value;

    fn change_kind(patch: &[Value]) -> Kind;

    /// The diff to store. Types whose values must not leave the agent drop them.
    fn stored_diff(patch: Vec<Value>) -> Vec<Value> {
        patch
    }

    /// Commit SHAs, image digests or pipeline IDs shared with other sources.
    fn revisions(&self) -> Vec<String> {
        Vec::new()
    }

    /// For a workload, how many of the pods it wants are ready.
    fn readiness(&self) -> Option<Readiness> {
        None
    }
}

fn spec<T: k8s_openapi::serde::Serialize>(spec: Option<&T>) -> Value {
    spec.map_or(Value::Null, |spec| {
        serde_json::to_value(spec).unwrap_or(Value::Null)
    })
}

/// A workload's spec with the values that can hold credentials replaced by
/// keyed hashes: every env value, and each container argument that names a
/// credential with its value, or follows one that does, as in `--password`
/// `hunter2`. A change still
/// shows, and `without_hashes` keeps the hashes out of the stored diff.
fn workload_spec<T: k8s_openapi::serde::Serialize>(spec: Option<&T>, hasher: &Hasher) -> Value {
    static NAMES: std::sync::LazyLock<Redactor> = std::sync::LazyLock::new(Redactor::builtin);
    let mut value = self::spec(spec);
    let Some(pod) = value.pointer_mut("/template/spec") else {
        return value;
    };
    for list in ["containers", "initContainers", "ephemeralContainers"] {
        let containers = pod.get_mut(list).and_then(Value::as_array_mut);
        for container in containers.into_iter().flatten() {
            let name = container["name"].as_str().unwrap_or_default().to_owned();
            let env = container.get_mut("env").and_then(Value::as_array_mut);
            for var in env.into_iter().flatten() {
                let key = format!("env/{name}/{}", var["name"].as_str().unwrap_or_default());
                if let Some(value) = var.get_mut("value")
                    && let Some(text) = value.as_str()
                {
                    *value = Value::String(hasher.hash(&key, text.as_bytes()));
                }
            }
            for field in ["command", "args"] {
                let items = container.get_mut(field).and_then(Value::as_array_mut);
                let mut after_credential = false;
                for (index, item) in items.into_iter().flatten().enumerate() {
                    let Some(text) = item.as_str().map(str::to_owned) else {
                        continue;
                    };
                    let names = NAMES.names_credential(&text);
                    // `--password=hunter2` holds its own value; `--password`
                    // `hunter2` puts it in the next item.
                    let holds_value = names && text.contains('=');
                    if holds_value || (after_credential && !text.starts_with('-')) {
                        let key = format!("{field}/{name}/{index}");
                        *item = Value::String(hasher.hash(&key, text.as_bytes()));
                    }
                    after_credential = names && !holds_value;
                }
            }
        }
    }
    value
}

/// `deploy`, unless the replica count is all that changed. A new workload
/// has no patch, and is a deploy.
fn workload_kind(patch: &[Value]) -> Kind {
    if !patch.is_empty() && patch.iter().all(|op| op["path"] == "/replicas") {
        Kind::Scale
    } else {
        Kind::Deploy
    }
}

/// The annotation a deploy job sets to the commit it rolls out.
const REVISION_ANNOTATION: &str = "tidemark.dev/revision";

/// What links a rollout to the rest of its change: the pinned image digest,
/// the commit in a `tidemark.dev/revision` annotation (pod template first,
/// then the workload), and an image tag that is a full commit SHA.
fn workload_revisions(meta: &ObjectMeta, template: Option<&PodTemplateSpec>) -> Vec<String> {
    let annotated = |meta: Option<&ObjectMeta>| {
        meta?
            .annotations
            .as_ref()?
            .get(REVISION_ANNOTATION)
            .and_then(|value| commit_sha(value.trim()))
    };
    let annotation =
        annotated(template.and_then(|t| t.metadata.as_ref())).or_else(|| annotated(Some(meta)));
    digest(template)
        .into_iter()
        .chain(annotation)
        .chain(tagged_commit(template))
        .collect()
}

/// The commit an image tag names, when exactly one commit SHA appears among
/// the pod's tags. Sidecars with version tags don't count against it.
fn tagged_commit(template: Option<&PodTemplateSpec>) -> Option<String> {
    let containers = &template?.spec.as_ref()?.containers;
    let mut shas = containers
        .iter()
        .filter_map(|c| image_tag(c.image.as_deref()?))
        .filter_map(commit_sha);
    let first = shas.next()?;
    shas.all(|sha| sha == first).then_some(first)
}

/// The tag in `registry:5000/team/app:tag@digest`.
fn image_tag(image: &str) -> Option<&str> {
    let image = image.split_once('@').map_or(image, |(name, _)| name);
    let last = image.rsplit_once('/').map_or(image, |(_, last)| last);
    last.split_once(':').map(|(_, tag)| tag)
}

/// The image digest, when exactly one digest pins the pod's containers.
fn digest(template: Option<&PodTemplateSpec>) -> Option<String> {
    let containers = &template?.spec.as_ref()?.containers;
    let mut digests = containers.iter().map(|c| {
        c.image
            .as_deref()?
            .split_once('@')
            .map(|(_, d)| d.to_owned())
    });
    let first = digests.next()??;
    digests
        .all(|d| d.as_deref() == Some(first.as_str()))
        .then_some(first)
}

impl Watched for Deployment {
    fn compared(&self, hasher: &Hasher) -> Value {
        workload_spec(self.spec.as_ref(), hasher)
    }
    fn stored_diff(patch: Vec<Value>) -> Vec<Value> {
        diff::without_hashes(patch)
    }
    fn change_kind(patch: &[Value]) -> Kind {
        workload_kind(patch)
    }
    fn revisions(&self) -> Vec<String> {
        workload_revisions(&self.metadata, self.spec.as_ref().map(|s| &s.template))
    }
    fn readiness(&self) -> Option<Readiness> {
        Some(Readiness {
            ready: self
                .status
                .as_ref()
                .and_then(|s| s.ready_replicas)
                .unwrap_or(0),
            desired: self.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1),
            updated: self
                .status
                .as_ref()
                .and_then(|s| s.updated_replicas)
                .unwrap_or(0),
            pods: self.status.as_ref().and_then(|s| s.replicas).unwrap_or(0),
        })
    }
}

impl Watched for StatefulSet {
    fn compared(&self, hasher: &Hasher) -> Value {
        workload_spec(self.spec.as_ref(), hasher)
    }
    fn stored_diff(patch: Vec<Value>) -> Vec<Value> {
        diff::without_hashes(patch)
    }
    fn change_kind(patch: &[Value]) -> Kind {
        workload_kind(patch)
    }
    fn revisions(&self) -> Vec<String> {
        workload_revisions(&self.metadata, self.spec.as_ref().map(|s| &s.template))
    }
    fn readiness(&self) -> Option<Readiness> {
        Some(Readiness {
            ready: self
                .status
                .as_ref()
                .and_then(|s| s.ready_replicas)
                .unwrap_or(0),
            desired: self.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1),
            updated: self
                .status
                .as_ref()
                .and_then(|s| s.updated_replicas)
                .unwrap_or(0),
            pods: self.status.as_ref().map_or(0, |s| s.replicas),
        })
    }
}

impl Watched for DaemonSet {
    fn compared(&self, hasher: &Hasher) -> Value {
        workload_spec(self.spec.as_ref(), hasher)
    }
    fn stored_diff(patch: Vec<Value>) -> Vec<Value> {
        diff::without_hashes(patch)
    }
    fn change_kind(_: &[Value]) -> Kind {
        Kind::Deploy
    }
    fn revisions(&self) -> Vec<String> {
        workload_revisions(&self.metadata, self.spec.as_ref().map(|s| &s.template))
    }
    /// A `DaemonSet` wants one pod on each node it is scheduled to.
    fn readiness(&self) -> Option<Readiness> {
        let status = self.status.as_ref();
        Some(Readiness {
            ready: status.map_or(0, |s| s.number_ready),
            desired: status.map_or(0, |s| s.desired_number_scheduled),
            updated: status.and_then(|s| s.updated_number_scheduled).unwrap_or(0),
            pods: status.map_or(0, |s| s.current_number_scheduled),
        })
    }
}

impl Watched for Service {
    fn compared(&self, _: &Hasher) -> Value {
        spec(self.spec.as_ref())
    }
    fn change_kind(_: &[Value]) -> Kind {
        Kind::Network
    }
}

impl Watched for ConfigMap {
    fn compared(&self, hasher: &Hasher) -> Value {
        hasher.hash_values(self)
    }
    fn change_kind(_: &[Value]) -> Kind {
        Kind::Config
    }
    fn stored_diff(patch: Vec<Value>) -> Vec<Value> {
        diff::without_values(patch)
    }
}

impl Watched for HorizontalPodAutoscaler {
    fn compared(&self, _: &Hasher) -> Value {
        spec(self.spec.as_ref())
    }
    fn change_kind(_: &[Value]) -> Kind {
        Kind::Scale
    }
}

impl Watched for Node {
    fn compared(&self, _: &Hasher) -> Value {
        spec(self.spec.as_ref())
    }
    fn change_kind(_: &[Value]) -> Kind {
        Kind::Infra
    }
}

/// One line about a stored diff, such as `image payments:1.42 → payments:1.43`.
pub fn summarise(diff: &[Value]) -> String {
    let mut parts = Vec::new();
    let mut old = None;
    for op in diff {
        let path = readable(op["path"].as_str().unwrap_or_default());
        match op["op"].as_str() {
            Some("test") => old = Some(&op["value"]),
            Some("replace") => match old.take() {
                Some(before) => {
                    parts.push(format!("{path} {} → {}", show(before), show(&op["value"])));
                }
                None => parts.push(format!("{path} changed")),
            },
            // A value too long or nested to show, or hidden, was added.
            Some("add") => match show(&op["value"]).as_str() {
                "changed" => parts.push(format!("{path} added")),
                shown => parts.push(format!("{path} set to {shown}")),
            },
            Some("remove") => {
                old = None;
                parts.push(format!("{path} removed"));
            }
            _ => {}
        }
    }
    let more = parts.len().saturating_sub(SUMMARY_FIELDS);
    parts.truncate(SUMMARY_FIELDS);
    let mut summary = parts.join(", ");
    if more > 0 {
        let _ = write!(summary, " and {more} more");
    }
    summary
}

/// `/template/spec/containers/0/image` reads `image`; other paths read as
/// dotted names without the pod template's prefix.
fn readable(path: &str) -> String {
    let path = path
        .trim_start_matches('/')
        .trim_start_matches("template/spec/")
        .replace("~1", "/")
        .replace("~0", "~");
    if path.starts_with("containers/") && path.ends_with("/image") {
        return "image".to_owned();
    }
    path.replace('/', ".")
}

fn show(value: &Value) -> String {
    let text = match value {
        Value::String(s) => s.clone(),
        Value::Null => "none".to_owned(),
        other => other.to_string(),
    };
    if text.chars().count() > SUMMARY_VALUE_CHARS || value.is_object() || value.is_array() {
        "changed".to_owned()
    } else {
        text
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use k8s_openapi::api::{
        apps::v1::DeploymentSpec,
        core::v1::{Container, PodSpec, PodTemplateSpec},
    };
    use serde_json::json;

    use super::*;
    use crate::configmap::tests::{configmap, hasher};

    /// The stored diff and summary for a Deployment whose only container
    /// goes from `old` to `new`, as the watcher builds them.
    fn stored(old: Container, new: Container) -> (Vec<Value>, String) {
        let with = |container: Container| {
            let mut d = deployment("payments:1", 3);
            d.spec
                .as_mut()
                .unwrap()
                .template
                .spec
                .as_mut()
                .unwrap()
                .containers = vec![container];
            d.compared(&hasher())
        };
        let diff = Deployment::stored_diff(diff::patch(&with(old), &with(new)));
        let summary = summarise(&diff);
        (diff, summary)
    }

    fn app(env: &[(&str, &str)], args: &[&str]) -> Container {
        Container {
            name: "app".into(),
            image: Some("payments:1".into()),
            env: Some(
                env.iter()
                    .map(|(name, value)| k8s_openapi::api::core::v1::EnvVar {
                        name: (*name).into(),
                        value: Some((*value).into()),
                        ..Default::default()
                    })
                    .collect(),
            ),
            args: Some(args.iter().map(|&a| a.into()).collect()),
            ..Container::default()
        }
    }

    #[test]
    fn a_changed_env_value_shows_as_changed_and_never_leaves() {
        let (diff, summary) = stored(
            app(&[("LOG_LEVEL", "info"), ("DB_PASSWORD", "old-marker")], &[]),
            app(&[("LOG_LEVEL", "info"), ("DB_PASSWORD", "new-marker")], &[]),
        );
        let text = serde_json::to_string(&diff).unwrap();
        assert!(!text.contains("marker") && !text.contains(HASH), "{text}");
        assert_eq!(
            diff,
            [
                json!({"op": "replace", "path": "/template/spec/containers/0/env/1/value", "value": "changed"})
            ]
        );
        assert_eq!(summary, "containers.0.env.1.value changed");
    }

    #[test]
    fn an_added_env_entry_and_credential_args_show_no_value() {
        let (diff, summary) = stored(
            app(
                &[],
                &[
                    "--port",
                    "8080",
                    "--password",
                    "old-arg-marker",
                    "--token=old-marker",
                ],
            ),
            app(
                &[("STRIPE_KEY", "sk-marker")],
                &[
                    "--port",
                    "9090",
                    "--password",
                    "new-arg-marker",
                    "--token=new-marker",
                ],
            ),
        );
        let text = serde_json::to_string(&diff).unwrap() + &summary;
        assert!(!text.contains("marker") && !text.contains(HASH), "{text}");
        // What isn't a credential still shows.
        assert!(summary.contains("8080 → 9090"), "{summary}");
        assert!(
            text.contains("STRIPE_KEY") && text.contains("hidden"),
            "{text}"
        );
    }

    const HASH: &str = crate::configmap::HASH_PREFIX;

    pub(crate) fn deployment(image: &str, replicas: i32) -> Deployment {
        Deployment {
            spec: Some(DeploymentSpec {
                replicas: Some(replicas),
                template: PodTemplateSpec {
                    spec: Some(PodSpec {
                        containers: vec![Container {
                            name: "app".into(),
                            image: Some(image.into()),
                            ..Container::default()
                        }],
                        ..PodSpec::default()
                    }),
                    ..PodTemplateSpec::default()
                },
                ..DeploymentSpec::default()
            }),
            ..Deployment::default()
        }
    }

    fn change<K: Watched>(old: &K, new: &K) -> (Kind, String) {
        let patch = diff::patch(&old.compared(&hasher()), &new.compared(&hasher()));
        let kind = K::change_kind(&patch);
        (kind, summarise(&K::stored_diff(patch)))
    }

    #[test]
    fn classifies_image_and_replica_changes() {
        assert_eq!(
            change(
                &deployment("payments:1.42", 3),
                &deployment("payments:1.43", 3)
            ),
            (
                Kind::Deploy,
                "image payments:1.42 → payments:1.43".to_owned()
            )
        );
        assert_eq!(
            change(&deployment("web:1", 3), &deployment("web:1", 5)),
            (Kind::Scale, "replicas 3 → 5".to_owned())
        );
    }

    #[test]
    fn configmap_diff_names_keys_without_values() {
        let old = configmap(&[("cache_ttl", "60s"), ("db_password", "hunter2hunter2")]);
        let new = configmap(&[("cache_ttl", "120s"), ("db_password", "correct-horse")]);
        let patch = diff::patch(&old.compared(&hasher()), &new.compared(&hasher()));
        let stored = ConfigMap::stored_diff(patch);
        let text = serde_json::to_string(&stored).unwrap();
        for value in ["60s", "120s", "hunter2", "correct-horse", "hmac-sha256"] {
            assert!(!text.contains(value), "{value} leaked into {text}");
        }
        assert_eq!(
            summarise(&stored),
            "data.cache_ttl changed, data.db_password changed"
        );
    }

    #[test]
    fn a_new_workload_is_a_deploy() {
        assert_eq!(workload_kind(&[]), Kind::Deploy);
    }

    #[test]
    fn an_added_value_too_big_to_show_reads_added() {
        let diff = vec![json!({
            "op": "add",
            "path": "/template/metadata/annotations",
            "value": { "tidemark.dev/revision": "dc1c2e299cce0ebf019e3f0f924265a10a1692ac" }
        })];
        assert_eq!(summarise(&diff), "template.metadata.annotations added");
    }

    #[test]
    fn summary_counts_fields_past_three() {
        let diff = vec![
            json!({ "op": "add", "path": "/a", "value": 1 }),
            json!({ "op": "add", "path": "/b", "value": 2 }),
            json!({ "op": "add", "path": "/c", "value": 3 }),
            json!({ "op": "add", "path": "/d", "value": 4 }),
        ];
        assert_eq!(
            summarise(&diff),
            "a set to 1, b set to 2, c set to 3 and 1 more"
        );
    }

    #[test]
    fn revision_is_the_pinned_image_digest() {
        assert_eq!(
            deployment("payments@sha256:abc", 1).revisions(),
            ["sha256:abc"]
        );
        assert!(deployment("payments:1.43", 1).revisions().is_empty());
    }

    fn containers(d: &mut Deployment) -> &mut Vec<Container> {
        &mut d
            .spec
            .as_mut()
            .unwrap()
            .template
            .spec
            .as_mut()
            .unwrap()
            .containers
    }

    const SHA: &str = "279484c09fbe69ededfced8c1bb6e6d24616b468";

    #[test]
    fn image_tag_that_is_a_commit_sha_links_the_rollout() {
        let tagged = deployment(&format!("registry:5000/shop/payments:{SHA}"), 1);
        assert_eq!(tagged.revisions(), [SHA]);
        let pinned = deployment(&format!("payments:{}@sha256:abc", SHA.to_uppercase()), 1);
        assert_eq!(pinned.revisions(), ["sha256:abc", SHA]);
        assert!(
            deployment("registry:5000/payments", 1)
                .revisions()
                .is_empty()
        );
    }

    #[test]
    fn sidecar_tags_dont_hide_the_commit_but_two_commits_do() {
        let mut both = deployment(&format!("payments:{SHA}"), 1);

        containers(&mut both).push(Container {
            name: "proxy".into(),
            image: Some("envoy:v1.31".into()),
            ..Container::default()
        });
        assert_eq!(both.revisions(), [SHA]);
        let other = SHA.replace('2', "3");
        containers(&mut both).push(Container {
            name: "worker".into(),
            image: Some(format!("worker:{other}")),
            ..Container::default()
        });
        assert!(both.revisions().is_empty());
    }

    #[test]
    fn revision_annotation_prefers_the_pod_template() {
        let annotate = |meta: &mut Option<ObjectMeta>, value: &str| {
            meta.get_or_insert_with(ObjectMeta::default)
                .annotations
                .get_or_insert_with(Default::default)
                .insert("tidemark.dev/revision".into(), value.into());
        };
        let mut workload = deployment("payments:1.43", 1);
        let mut meta = Some(workload.metadata.clone());
        annotate(&mut meta, SHA);
        workload.metadata = meta.unwrap();
        assert_eq!(workload.revisions(), [SHA]);

        let other = SHA.replace('2', "3");
        annotate(
            &mut workload.spec.as_mut().unwrap().template.metadata,
            &other,
        );
        assert_eq!(workload.revisions(), [other]);

        annotate(
            &mut workload.spec.as_mut().unwrap().template.metadata,
            "main",
        );
        assert_eq!(
            workload.revisions(),
            [SHA],
            "a value that isn't a SHA is skipped"
        );
    }
}
