//! What counts as a change for each watched type, and how it reads.

use std::fmt::{Debug, Write as _};

use k8s_openapi::{
    api::{
        apps::v1::{DaemonSet, Deployment, StatefulSet},
        autoscaling::v2::HorizontalPodAutoscaler,
        core::v1::{ConfigMap, Node, Service},
    },
    serde::de::DeserializeOwned,
};
use kube::Resource;
use serde_json::Value;
use tidemark_core::Kind;

use crate::{configmap::Hasher, diff};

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

    /// A commit SHA, image digest or pipeline ID shared with other sources.
    fn revision(&self) -> Option<String> {
        None
    }
}

fn spec<T: k8s_openapi::serde::Serialize>(spec: Option<&T>) -> Value {
    spec.map_or(Value::Null, |spec| {
        serde_json::to_value(spec).unwrap_or(Value::Null)
    })
}

/// `deploy`, unless the replica count is all that changed.
fn workload_kind(patch: &[Value]) -> Kind {
    if patch.iter().all(|op| op["path"] == "/replicas") {
        Kind::Scale
    } else {
        Kind::Deploy
    }
}

/// The image digest, when exactly one digest pins the pod's containers.
fn digest(template: Option<&k8s_openapi::api::core::v1::PodTemplateSpec>) -> Option<String> {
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
    fn compared(&self, _: &Hasher) -> Value {
        spec(self.spec.as_ref())
    }
    fn change_kind(patch: &[Value]) -> Kind {
        workload_kind(patch)
    }
    fn revision(&self) -> Option<String> {
        digest(self.spec.as_ref().map(|s| &s.template))
    }
}

impl Watched for StatefulSet {
    fn compared(&self, _: &Hasher) -> Value {
        spec(self.spec.as_ref())
    }
    fn change_kind(patch: &[Value]) -> Kind {
        workload_kind(patch)
    }
    fn revision(&self) -> Option<String> {
        digest(self.spec.as_ref().map(|s| &s.template))
    }
}

impl Watched for DaemonSet {
    fn compared(&self, _: &Hasher) -> Value {
        spec(self.spec.as_ref())
    }
    fn change_kind(_: &[Value]) -> Kind {
        Kind::Deploy
    }
    fn revision(&self) -> Option<String> {
        digest(self.spec.as_ref().map(|s| &s.template))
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
            Some("add") if op["value"] == "changed" => parts.push(format!("{path} added")),
            Some("add") => parts.push(format!("{path} set to {}", show(&op["value"]))),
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
            deployment("payments@sha256:abc", 1).revision().as_deref(),
            Some("sha256:abc")
        );
        assert_eq!(deployment("payments:1.43", 1).revision(), None);
    }
}
