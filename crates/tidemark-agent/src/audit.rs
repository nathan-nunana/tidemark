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
    #[serde(rename = "requestURI", default)]
    request_uri: String,
    #[serde(default, with = "time::serde::rfc3339::option")]
    request_received_timestamp: Option<OffsetDateTime>,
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
    #[serde(default)]
    managed_fields: Vec<ManagedField>,
}

/// When each manager last wrote the object; only the times are read.
#[derive(Debug, Deserialize)]
struct ManagedField {
    #[serde(default, with = "time::serde::rfc3339::option")]
    time: Option<OffsetDateTime>,
    subresource: Option<String>,
}

impl ResponseMetadata {
    /// Whether the object was written at or after `requested`. A no-op update
    /// answers with the current version without writing, so its version
    /// belongs to an earlier change. Write times are whole seconds.
    fn written_since(&self, requested: OffsetDateTime) -> bool {
        let requested = requested.replace_nanosecond(0).unwrap_or(requested);
        self.managed_fields
            .iter()
            .filter(|f| f.subresource.as_deref() != Some("status"))
            .filter_map(|f| f.time)
            .any(|t| t >= requested)
    }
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

/// Reads one audit event. Only completed, successful writes count, and
/// dry runs don't.
pub fn read(event: AuditEvent, cluster: &str) -> Option<Found> {
    let action = match event.verb.as_str() {
        "create" => "create",
        "update" | "patch" => "update",
        "delete" | "deletecollection" => "delete",
        _ => return None,
    };
    let succeeded = event
        .response_status
        .as_ref()
        .is_some_and(|s| (200..300).contains(&s.code));
    if event.stage != "ResponseComplete" || !succeeded || is_dry_run(&event.request_uri) {
        return None;
    }
    let object = event.object_ref.as_ref()?;
    // Status writes aren't changes; `scale` sets replicas on the object.
    if object.subresource.as_deref().is_some_and(|s| s != "scale") {
        return None;
    }
    let kind = kind_of(&object.api_group, object.resource.as_deref()?)?;
    if kind == "Secret" {
        return secret_change(&event, cluster, action).map(|c| Found::Secret(Box::new(c)));
    }
    if event.verb == "deletecollection" {
        // The watcher reports each object; the audit event names none of them.
        return None;
    }
    let metadata = event.response_object.as_ref()?.metadata.as_ref()?;
    if action == "update" {
        let requested = event.request_received_timestamp?;
        if !metadata.written_since(requested) {
            return None;
        }
    }
    let name = object.name.clone().or_else(|| metadata.name.clone())?;
    let qualified = qualify(object.namespace.as_deref(), &name);
    Some(Found::Actor(Attribution {
        raw_ref: raw_ref(
            cluster,
            kind,
            &qualified,
            metadata.resource_version.as_deref()?,
            action == "delete",
        ),
        actor: event.user.username,
    }))
}

fn is_dry_run(request_uri: &str) -> bool {
    request_uri
        .split_once('?')
        .is_some_and(|(_, query)| query.split('&').any(|p| p.starts_with("dryRun=")))
}

fn qualify(namespace: Option<&str>, name: &str) -> String {
    namespace.map_or_else(|| name.to_owned(), |ns| format!("{ns}/{name}"))
}

/// A Secret write as a change of its own: which Secret, who and when, never
/// the value. Audit policies log Secrets without a `resourceVersion`, so the
/// key is built from the event itself.
fn secret_change(event: &AuditEvent, cluster: &str, action: &str) -> Option<IncomingChange> {
    let object = event.object_ref.as_ref()?;
    let namespace = object.namespace.clone();
    let (name, subject) = if event.verb == "deletecollection" {
        let place = namespace.as_deref().map_or_else(
            || "all namespaces".to_owned(),
            |ns| format!("namespace {ns}"),
        );
        (None, format!("Secrets in {place}"))
    } else {
        let name = object.name.clone().or_else(|| {
            event
                .response_object
                .as_ref()?
                .metadata
                .as_ref()?
                .name
                .clone()
        })?;
        let subject = format!("Secret {}", qualify(namespace.as_deref(), &name));
        (Some(name), subject)
    };
    let what = match (event.verb.as_str(), action) {
        ("deletecollection", _) => "deleted together",
        (_, "update") => "changed",
        (_, "create") => "created",
        _ => "deleted",
    };
    // A client can choose its own audit ID, so it alone can't tell two
    // writes apart; the verb and the server's timestamp do.
    let audit_id: String = event
        .audit_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(64)
        .collect();
    let scope = name.as_deref().map_or_else(
        || namespace.clone().unwrap_or_default(),
        |name| qualify(namespace.as_deref(), name),
    );
    Some(IncomingChange {
        occurred_at: event.stage_timestamp,
        source: Source::Kubernetes,
        kind: Kind::Secret,
        action: action.to_owned(),
        actor: event.user.username.clone(),
        target: Target {
            cluster: Some(cluster.to_owned()),
            namespace,
            resource_type: Some("Secret".to_owned()),
            name,
            ..Target::default()
        },
        service: None,
        summary: format!("{subject}: {what}"),
        diff: None,
        risk: risk(Kind::Secret),
        links: Vec::new(),
        raw_ref: format!(
            "k8s:{cluster}/Secret/{scope}/audit/{}/{}/{audit_id}",
            event.verb,
            event.stage_timestamp.unix_timestamp_nanos(),
        ),
        revision: None,
        found_late: false,
    })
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
                {"name": "app", "env": [{"name": "DB_HOST", "value": "test-only-marker"}]}
            ]}}}},
            "responseObject": {
                "metadata": {
                    "name": "payments", "namespace": "shop", "resourceVersion": "812",
                    "managedFields": [
                        {"manager": "kubectl", "operation": "Update", "time": "2026-12-30T02:14:07Z"},
                        {"manager": "kube-controller-manager", "operation": "Update",
                         "subresource": "status", "time": "2026-12-30T02:20:00Z"}
                    ]
                },
                "spec": {"template": {"spec": {"containers": [
                    {"name": "app", "env": [{"name": "DB_HOST", "value": "test-only-marker"}]}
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
        assert!(!format!("{parsed:?}").contains("test-only-marker"));
        let found = read(parsed, "kind").unwrap();
        assert!(!format!("{found:?}").contains("test-only-marker"));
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
            "requestObject": {"data": {"db-host": "dGVzdC1vbmx5LW1hcmtlcg=="}},
            "responseObject": null
        }));
        let Some(Found::Secret(change)) = read(secret, "kind") else {
            panic!("expected a Secret change")
        };
        assert_eq!(change.summary, "Secret shop/db: changed");
        assert_eq!(change.actor, "kubernetes-admin");
        assert_eq!(change.kind, Kind::Secret);
        assert_eq!(
            change.raw_ref,
            "k8s:kind/Secret/shop/db/audit/update/1798596847120000000/4d2e"
        );
        assert_eq!(change.occurred_at.unix_timestamp(), 1_798_596_847);
        assert!(change.diff.is_none());
        let json = serde_json::to_string(&change).unwrap();
        assert!(!json.contains("dGVzdC1vbmx5"), "{json}");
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
    fn dry_run_is_ignored() {
        let uri =
            "/apis/apps/v1/namespaces/shop/deployments/payments?dryRun=All&fieldManager=kubectl";
        assert_eq!(read(event(&json!({"requestURI": uri})), "kind"), None);
    }

    #[test]
    fn no_op_update_attributes_nothing() {
        // Only the status was written after the request; the spec's last
        // write is older, so version 812 belongs to an earlier change.
        let no_op = event(&json!({"requestReceivedTimestamp": "2026-12-30T02:15:00Z"}));
        assert_eq!(read(no_op, "kind"), None);
    }

    #[test]
    fn same_audit_id_twice_gives_two_secret_changes() {
        let secret = |at: &str| {
            event(&json!({
                "level": "Metadata",
                "verb": "update",
                "objectRef": {"resource": "secrets", "namespace": "shop", "name": "db"},
                "responseObject": null,
                "stageTimestamp": at
            }))
        };
        let first = read(secret("2026-12-30T02:14:07.120000Z"), "kind");
        let second = read(secret("2026-12-30T02:14:09.500000Z"), "kind");
        let (Some(Found::Secret(first)), Some(Found::Secret(second))) = (first, second) else {
            panic!("expected Secret changes")
        };
        assert_ne!(first.raw_ref, second.raw_ref);
    }

    #[test]
    fn secret_collection_delete_is_reported() {
        let deleted = event(&json!({
            "level": "Metadata",
            "verb": "deletecollection",
            "objectRef": {"resource": "secrets", "namespace": "shop"},
            "responseObject": null
        }));
        let Some(Found::Secret(change)) = read(deleted, "kind") else {
            panic!("expected a Secret change")
        };
        assert_eq!(
            change.summary,
            "Secrets in namespace shop: deleted together"
        );
        assert_eq!(change.action, "delete");
        assert!(change.target.name.is_none());
    }

    #[test]
    fn scale_subresource_attributes_the_object() {
        let scaled = event(&json!({"objectRef": {"resource": "deployments",
            "subresource": "scale", "namespace": "shop", "name": "payments", "apiGroup": "apps"}}));
        assert!(matches!(read(scaled, "kind"), Some(Found::Actor(_))));
    }
}
