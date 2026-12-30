//! Kubernetes audit events: who made each change, and Secret changes, which
//! the agent can't watch.
//!
//! An audit event names its actor exactly, but it attaches to a watched
//! change only when the resource, namespace, name and `resourceVersion` all
//! match. Audit policies usually log `ConfigMap`s and Secrets at Metadata
//! level, without a `resourceVersion`, so `ConfigMap` actors stay unknown.
//!
//! Events can carry request and response bodies, env values included. Only
//! the fields below are parsed; the rest is never kept, logged or sent.

use serde::{Deserialize, Serialize};
use tidemark_core::{IncomingChange, Kind, Source, Target};
use time::OffsetDateTime;

use crate::{
    push::Buffer,
    watch::{raw_ref, risk},
};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEvent {
    #[serde(rename = "auditID")]
    audit_id: String,
    stage: String,
    verb: String,
    user: User,
    object_ref: Option<ObjectRef>,
    response_status: Option<ResponseStatus>,
    response_object: Option<ResponseObject>,
    #[serde(with = "time::serde::rfc3339")]
    stage_timestamp: OffsetDateTime,
}

#[derive(Debug, Deserialize)]
struct User {
    username: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ObjectRef {
    resource: Option<String>,
    namespace: Option<String>,
    name: Option<String>,
    #[serde(default)]
    api_group: String,
    subresource: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResponseStatus {
    code: u16,
}

/// Only the response's metadata is read, never its spec or data.
#[derive(Debug, Deserialize)]
struct ResponseObject {
    metadata: Option<ResponseMetadata>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResponseMetadata {
    name: Option<String>,
    resource_version: Option<String>,
}

/// A batch the API server posts to an audit webhook. Items are read one by
/// one, so an event in an unexpected shape doesn't lose the rest.
#[derive(Debug, Deserialize)]
pub struct EventList {
    pub items: Vec<serde_json::Value>,
}

/// Who made the change stored under `raw_ref`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Attribution {
    pub raw_ref: String,
    pub actor: String,
}

/// What an audit event tells Tidemark.
#[derive(Debug, PartialEq)]
pub enum Found {
    Actor(Attribution),
    /// A Secret write. It names the Secret and who wrote it, never the value.
    Secret(Box<IncomingChange>),
}

/// The kind the agent watches under each resource name, or `Secret`.
fn kind_of(api_group: &str, resource: &str) -> Option<&'static str> {
    Some(match (api_group, resource) {
        ("apps", "deployments") => "Deployment",
        ("apps", "statefulsets") => "StatefulSet",
        ("apps", "daemonsets") => "DaemonSet",
        ("", "services") => "Service",
        ("", "configmaps") => "ConfigMap",
        ("", "nodes") => "Node",
        ("", "secrets") => "Secret",
        ("autoscaling", "horizontalpodautoscalers") => "HorizontalPodAutoscaler",
        _ => return None,
    })
}

/// Reads one audit event. Only completed, successful writes count.
pub fn read(event: AuditEvent, cluster: &str) -> Option<Found> {
    let action = match event.verb.as_str() {
        "create" => "create",
        "update" | "patch" => "update",
        "delete" => "delete",
        _ => return None,
    };
    let succeeded = event
        .response_status
        .as_ref()
        .is_some_and(|s| (200..300).contains(&s.code));
    if event.stage != "ResponseComplete" || !succeeded {
        return None;
    }
    let object = event.object_ref?;
    // Status writes aren't changes; `scale` sets replicas on the object.
    if object.subresource.as_deref().is_some_and(|s| s != "scale") {
        return None;
    }
    let kind = kind_of(&object.api_group, object.resource.as_deref()?)?;
    let metadata = event.response_object.and_then(|o| o.metadata);
    let name = object
        .name
        .or_else(|| metadata.as_ref().and_then(|m| m.name.clone()))?;
    let qualified = object
        .namespace
        .as_ref()
        .map_or_else(|| name.clone(), |ns| format!("{ns}/{name}"));
    let actor = event.user.username;

    if kind == "Secret" {
        let what = format!("{action}d").replace("updated", "changed");
        return Some(Found::Secret(Box::new(IncomingChange {
            occurred_at: event.stage_timestamp,
            source: Source::Kubernetes,
            kind: Kind::Secret,
            action: action.to_owned(),
            actor,
            target: Target {
                cluster: Some(cluster.to_owned()),
                namespace: object.namespace,
                resource_type: Some(kind.to_owned()),
                name: Some(name),
                ..Target::default()
            },
            service: None,
            summary: format!("{kind} {qualified}: {what}"),
            diff: None,
            risk: risk(Kind::Secret),
            links: Vec::new(),
            raw_ref: format!("k8s:{cluster}/{kind}/{qualified}/audit/{}", event.audit_id),
            revision: None,
            found_late: false,
        })));
    }

    let resource_version = metadata?.resource_version?;
    Some(Found::Actor(Attribution {
        raw_ref: raw_ref(
            cluster,
            kind,
            &qualified,
            &resource_version,
            action == "delete",
        ),
        actor,
    }))
}

/// Sends what an audit event tells Tidemark: actors to the server's actors
/// endpoint, Secret changes with the other changes.
pub fn dispatch(found: Found, changes: &Buffer, actors: &Buffer<Attribution>) {
    match found {
        Found::Actor(attribution) => actors.push(attribution),
        Found::Secret(change) => changes.push(*change),
    }
}

/// Reads an audit event in the API server's JSON and sends what it tells.
/// Returns false if the event wasn't in the expected shape.
pub fn handle(
    event: serde_json::Value,
    cluster: &str,
    changes: &Buffer,
    actors: &Buffer<Attribution>,
) -> bool {
    match serde_json::from_value::<AuditEvent>(event) {
        Ok(event) => {
            if let Some(found) = read(event, cluster) {
                dispatch(found, changes, actors);
            }
            true
        }
        Err(_) => false,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::{Value, json};

    use super::*;

    pub(crate) fn event_json(overrides: &Value) -> Value {
        let mut event = json!({
            "kind": "Event",
            "apiVersion": "audit.k8s.io/v1",
            "level": "RequestResponse",
            "auditID": "4d2e",
            "stage": "ResponseComplete",
            "requestURI": "/apis/apps/v1/namespaces/shop/deployments/payments",
            "verb": "patch",
            "user": {"username": "kubernetes-admin", "groups": ["kubeadm:cluster-admins"]},
            "objectRef": {
                "resource": "deployments",
                "namespace": "shop",
                "name": "payments",
                "apiGroup": "apps",
                "apiVersion": "v1"
            },
            "responseStatus": {"code": 200},
            "requestObject": {"spec": {"template": {"spec": {"containers": [
                {"name": "app", "env": [{"name": "DB_PASSWORD", "value": "hunter2"}]}
            ]}}}},
            "responseObject": {
                "metadata": {"name": "payments", "namespace": "shop", "resourceVersion": "812"},
                "spec": {"template": {"spec": {"containers": [
                    {"name": "app", "env": [{"name": "DB_PASSWORD", "value": "hunter2"}]}
                ]}}}
            },
            "requestReceivedTimestamp": "2026-12-30T02:14:06.900000Z",
            "stageTimestamp": "2026-12-30T02:14:07.120000Z"
        });
        if let (Value::Object(base), Value::Object(changes)) = (&mut event, overrides) {
            for (key, value) in changes {
                base.insert(key.clone(), value.clone());
            }
        }
        event
    }

    fn event(overrides: &Value) -> AuditEvent {
        serde_json::from_value(event_json(overrides)).unwrap()
    }

    #[test]
    fn audit_event_keeps_no_body_fields() {
        let parsed = event(&json!({}));
        assert!(!format!("{parsed:?}").contains("hunter2"));
        let found = read(parsed, "kind").unwrap();
        assert!(!format!("{found:?}").contains("hunter2"));
    }

    #[test]
    fn audit_raw_ref_matches_watcher_raw_ref() {
        // The watcher's raw_ref for the same Deployment at version 812; see
        // `watch::tests::image_update_emits_deploy_change`.
        assert_eq!(
            read(event(&json!({})), "kind"),
            Some(Found::Actor(Attribution {
                raw_ref: "k8s:kind/Deployment/shop/payments/812".into(),
                actor: "kubernetes-admin".into(),
            }))
        );
        let deleted = read(event(&json!({"verb": "delete"})), "kind").unwrap();
        let Found::Actor(deleted) = deleted else {
            panic!("expected an actor")
        };
        assert_eq!(
            deleted.raw_ref,
            "k8s:kind/Deployment/shop/payments/812/deleted"
        );
    }

    #[test]
    fn metadata_level_event_attributes_nothing() {
        let metadata_only = event(&json!({
            "level": "Metadata",
            "objectRef": {"resource": "configmaps", "namespace": "shop", "name": "app", "apiVersion": "v1"},
            "responseObject": null,
            "requestObject": null
        }));
        assert_eq!(read(metadata_only, "kind"), None);
    }

    #[test]
    fn secret_write_becomes_change_without_value() {
        let secret = event(&json!({
            "level": "Metadata",
            "verb": "update",
            "objectRef": {"resource": "secrets", "namespace": "shop", "name": "db", "apiVersion": "v1"},
            "requestObject": {"data": {"password": "aHVudGVyMg=="}},
            "responseObject": null
        }));
        let Some(Found::Secret(change)) = read(secret, "kind") else {
            panic!("expected a Secret change")
        };
        assert_eq!(change.summary, "Secret shop/db: changed");
        assert_eq!(change.actor, "kubernetes-admin");
        assert_eq!(change.kind, Kind::Secret);
        assert_eq!(change.raw_ref, "k8s:kind/Secret/shop/db/audit/4d2e");
        assert_eq!(change.occurred_at.unix_timestamp(), 1_798_596_847);
        assert!(change.diff.is_none());
        let json = serde_json::to_string(&change).unwrap();
        assert!(!json.contains("aHVudGVyMg"), "{json}");
    }

    #[test]
    fn failed_or_read_requests_are_ignored() {
        for overrides in [
            json!({"verb": "get"}),
            json!({"verb": "list"}),
            json!({"responseStatus": {"code": 409}}),
            json!({"stage": "RequestReceived"}),
            json!({"objectRef": {"resource": "deployments", "subresource": "status",
                "namespace": "shop", "name": "payments", "apiGroup": "apps"}}),
            json!({"objectRef": {"resource": "pods", "namespace": "shop", "name": "p"}}),
        ] {
            assert_eq!(read(event(&overrides), "kind"), None, "{overrides}");
        }
    }

    #[test]
    fn scale_subresource_attributes_the_object() {
        let scaled = event(&json!({"objectRef": {"resource": "deployments",
            "subresource": "scale", "namespace": "shop", "name": "payments", "apiGroup": "apps"}}));
        assert!(matches!(read(scaled, "kind"), Some(Found::Actor(_))));
    }
}
