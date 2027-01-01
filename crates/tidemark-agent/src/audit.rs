//! Kubernetes audit events: who made each change, and Secret changes, which
//! the agent can't watch.
//!
//! An audit event names its actor exactly, but it attaches to a watched
//! change only when the resource, namespace, name and `resourceVersion` all
//! match, or for a delete the object's UID. Audit policies usually log `ConfigMap`s and Secrets at Metadata
//! level, without a `resourceVersion`, so `ConfigMap` actors stay unknown.
//!
//! Events can carry request and response bodies, env values included. Only
//! the fields below are parsed; the rest is never kept, logged or sent.

use serde::{Deserialize, Serialize};
use tidemark_core::{IncomingChange, Kind, Source, Target};
use time::OffsetDateTime;

use reqwest::Url;

use crate::{
    push::Buffer,
    watch::{key_safe, raw_ref, sha256_hex},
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
    /// Read only for `dryRun`, which a delete may set in its body. Parsing
    /// it never fails, because the client chose its shape.
    #[serde(default, deserialize_with = "request_options")]
    request_object: Option<RequestOptions>,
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

/// The one field read from a request body: a delete's options can ask for a
/// dry run there. Nothing else in the body is kept.
#[derive(Debug)]
struct RequestOptions {
    dry_run: Option<Vec<String>>,
}

/// Any body at all, such as a JSON Patch array, gives `Some`; `dryRun` is
/// read only when it is a list of strings. The body itself is dropped here.
fn request_options<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<RequestOptions>, D::Error> {
    let body = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(body.filter(|b| !b.is_null()).map(|body| RequestOptions {
        dry_run: body
            .get("dryRun")
            .and_then(serde_json::Value::as_array)
            .and_then(|values| {
                values
                    .iter()
                    .map(|v| v.as_str().map(str::to_owned))
                    .collect()
            }),
    }))
}

/// Whether the API server only pretended to make the write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DryRun {
    No,
    Yes,
    /// A delete asked for one in its query, but its body, which can override
    /// the query, either wasn't logged or didn't say.
    Maybe,
}

/// Only the response's metadata is read, from a Scale its replica count,
/// and from the Status most kinds answer a delete with, the object's UID;
/// never any other spec or data.
#[derive(Debug, Deserialize)]
struct ResponseObject {
    metadata: Option<ResponseMetadata>,
    #[serde(default, deserialize_with = "scale_replicas")]
    spec: Option<i64>,
    details: Option<StatusDetails>,
}

#[derive(Debug, Deserialize)]
struct StatusDetails {
    uid: Option<String>,
}

/// `spec.replicas` when it is a number. Any other spec, such as a
/// Deployment's, is dropped here unread.
fn scale_replicas<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<i64>, D::Error> {
    let spec = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(spec.and_then(|spec| spec.get("replicas")?.as_i64()))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResponseMetadata {
    name: Option<String>,
    resource_version: Option<String>,
    uid: Option<String>,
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
    /// Whether a write time shows the object was written at or after
    /// `requested`. Write times are whole seconds.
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
    /// For a scale, whose response can't show that it wrote: the server
    /// names the actor only on a change that set replicas to exactly this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replicas: Option<i64>,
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
    if event.stage != "ResponseComplete" || !succeeded {
        return None;
    }
    let dry_run = dry_run(&event);
    if dry_run == DryRun::Yes {
        return None;
    }
    let object = event.object_ref.as_ref()?;
    // Status writes aren't changes; `scale` sets replicas on the object.
    if object.subresource.as_deref().is_some_and(|s| s != "scale") {
        return None;
    }
    let kind = kind_of(&object.api_group, object.resource.as_deref()?)?;
    if kind == "Secret" {
        return secret_change(&event, cluster, action, dry_run).map(|c| Found::Secret(Box::new(c)));
    }
    if event.verb == "deletecollection" {
        // The watcher reports each object; the audit event names none of them.
        return None;
    }
    if dry_run == DryRun::Maybe {
        // Naming someone for a write that may not have happened would guess.
        return None;
    }
    let response = event.response_object.as_ref()?;
    let metadata = response.metadata.as_ref();
    // An update that wrote nothing answers with an earlier change's version,
    // so an update names its actor only when a write time shows it wrote.
    // A scale answers with a Scale, which has no write times, and Kubernetes
    // records none for it, so the server checks instead that the change set
    // replicas to exactly what the scale asked for.
    let mut replicas = None;
    if object.subresource.as_deref() == Some("scale") {
        replicas = Some(response.spec?);
    } else if action == "update"
        && !event
            .request_received_timestamp
            .zip(metadata)
            .is_some_and(|(requested, metadata)| metadata.written_since(requested))
    {
        return None;
    }
    let name = object.name.clone().or_else(|| metadata?.name.clone())?;
    let qualified = qualify(object.namespace.as_deref(), &name);
    // Most kinds answer a delete with a Status that names only the object's
    // UID, so the watcher keys a delete by UID too.
    let version = if action == "delete" {
        metadata
            .and_then(|m| m.uid.clone())
            .or_else(|| response.details.as_ref()?.uid.clone())?
    } else {
        metadata?.resource_version.clone()?
    };
    Some(Found::Actor(Attribution {
        raw_ref: raw_ref(cluster, kind, &qualified, &version, action == "delete"),
        actor: event.user.username,
        replicas,
    }))
}

fn dry_run(event: &AuditEvent) -> DryRun {
    let asks = |values: &[String]| values.iter().any(|v| v == "All");
    // A delete's body can set or clear what its query asked for.
    if event.verb.starts_with("delete")
        && let Some(values) = event
            .request_object
            .as_ref()
            .and_then(|o| o.dry_run.as_ref())
    {
        return if asks(values) {
            DryRun::Yes
        } else {
            DryRun::No
        };
    }
    let query: Vec<String> = Url::parse("http://api")
        .and_then(|base| base.join(&event.request_uri))
        .map(|url| {
            url.query_pairs()
                .filter(|(key, _)| key == "dryRun")
                .map(|(_, value)| value.into_owned())
                .collect()
        })
        .unwrap_or_default();
    match (asks(&query), event.verb.starts_with("delete")) {
        (false, _) => DryRun::No,
        (true, false) => DryRun::Yes,
        // The body, logged without `dryRun` or not logged, may override the
        // query, so the write may have happened.
        (true, true) => DryRun::Maybe,
    }
}

fn qualify(namespace: Option<&str>, name: &str) -> String {
    namespace.map_or_else(|| name.to_owned(), |ns| format!("{ns}/{name}"))
}

/// A Secret write as a change of its own: which Secret, who and when, never
/// the value. Audit policies log Secrets without a `resourceVersion`, so the
/// key is built from the event itself.
fn secret_change(
    event: &AuditEvent,
    cluster: &str,
    action: &str,
    dry_run: DryRun,
) -> Option<IncomingChange> {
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
    // Metadata-level events show that a write succeeded, not whether the
    // value changed, so an update is "written".
    let mut what = match (event.verb.as_str(), action) {
        ("deletecollection", _) => "deleted together",
        (_, "update") => "written",
        (_, "create") => "created",
        _ => "deleted",
    }
    .to_owned();
    if dry_run == DryRun::Maybe {
        what.push_str(", unless it was the dry run its request asked for");
    }
    let scope = name.as_deref().map_or_else(
        || namespace.clone().unwrap_or_default(),
        |name| qualify(namespace.as_deref(), name),
    );
    // A client can choose its own audit ID, so it goes in only as part of a
    // digest with the verb and the server's own timestamp.
    let event_key = sha256_hex(&format!(
        "{}\n{}\n{}",
        event.verb,
        event.stage_timestamp.unix_timestamp_nanos(),
        event.audit_id
    ));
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
        risk: Kind::Secret.risk(),
        links: Vec::new(),
        raw_ref: format!(
            "k8s:{cluster}/Secret/{}/audit/{event_key}",
            key_safe(&scope)
        ),
        revisions: Vec::new(),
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
            let (id, verb) = (event.audit_id.clone(), event.verb.clone());
            let resource = event.object_ref.as_ref().map(|o| {
                let resource = o.resource.as_deref().unwrap_or_default();
                match &o.subresource {
                    Some(sub) => format!("{resource}/{sub}"),
                    None => resource.to_owned(),
                }
            });
            if let Some(found) = read(event, cluster) {
                match &found {
                    Found::Actor(a) => {
                        tracing::debug!(
                            id,
                            verb,
                            raw_ref = a.raw_ref,
                            "audit event names an actor"
                        );
                    }
                    Found::Secret(c) => {
                        tracing::debug!(
                            id,
                            verb,
                            summary = c.summary,
                            "audit event is a Secret change"
                        );
                    }
                }
                dispatch(found, changes, actors);
            } else {
                tracing::debug!(id, verb, resource, "audit event tells nothing");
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
                    "uid": "uid-payments",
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
                replicas: None,
            }))
        );
    }

    #[test]
    fn delete_names_its_actor_by_uid() {
        // Most kinds, Deployments among them, answer a delete with a Status
        // that names only the object's UID. This is k3s's answer, verbatim.
        let status = json!({
            "verb": "delete",
            "requestObject": null,
            "responseObject": {
                "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Success",
                "details": {"name": "payments", "group": "apps", "kind": "deployments", "uid": "uid-payments"}
            }
        });
        // A delete that waits on finalizers answers with the object itself.
        let object = json!({"verb": "delete"});
        for response in [status, object] {
            assert_eq!(
                read(event(&response), "kind"),
                Some(Found::Actor(Attribution {
                    // See `watch::tests::delete_emits_delete_change`.
                    raw_ref: "k8s:kind/Deployment/shop/payments/uid-payments/deleted".into(),
                    actor: "kubernetes-admin".into(),
                    replicas: None,
                })),
                "{response}"
            );
        }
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
        assert_eq!(change.summary, "Secret shop/db: written");
        assert_eq!(change.actor, "kubernetes-admin");
        assert_eq!(change.kind, Kind::Secret);
        assert!(
            change.raw_ref.starts_with("k8s:kind/Secret/shop/db/audit/"),
            "{}",
            change.raw_ref
        );
        assert!(!change.raw_ref.contains("4d2e"));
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
    fn dry_run_needs_the_real_parameter() {
        let at = |query: &str| {
            let uri = format!("/apis/apps/v1/namespaces/shop/deployments/payments?{query}");
            read(event(&json!({ "requestURI": uri })), "kind")
        };
        assert_eq!(at("dry%52un=All"), None, "an encoded key is still dryRun");
        assert!(at("dryRunX=All").is_some());
        assert!(at("dryRun=").is_some());
    }

    #[test]
    fn delete_body_overrides_dry_run_query() {
        let uri = "/apis/apps/v1/namespaces/shop/deployments/payments?dryRun=All";
        let real = event(&json!({
            "verb": "delete", "requestURI": uri, "requestObject": {"kind": "DeleteOptions", "dryRun": []}
        }));
        assert!(read(real, "kind").is_some());
        let dry = event(&json!({
            "verb": "delete", "requestObject": {"kind": "DeleteOptions", "dryRun": ["All"]}
        }));
        assert_eq!(read(dry, "kind"), None);
    }

    #[test]
    fn delete_body_without_dry_run_leaves_it_undecided() {
        let uri = "/api/v1/namespaces/shop/secrets/db?dryRun=All";
        let secret = event(&json!({
            "level": "Request",
            "verb": "delete",
            "requestURI": uri,
            "objectRef": {"resource": "secrets", "namespace": "shop", "name": "db"},
            "requestObject": {"kind": "DeleteOptions", "apiVersion": "v1"},
            "responseObject": null
        }));
        let Some(Found::Secret(change)) = read(secret, "kind") else {
            panic!("the deletion should be reported")
        };
        assert!(
            change
                .summary
                .ends_with("unless it was the dry run its request asked for")
        );

        let deployment = event(&json!({
            "verb": "delete",
            "requestURI": "/apis/apps/v1/namespaces/shop/deployments/payments?dryRun=All",
            "requestObject": {"kind": "DeleteOptions", "apiVersion": "v1"}
        }));
        assert_eq!(
            read(deployment, "kind"),
            None,
            "no actor for a write that may not have happened"
        );
    }

    #[test]
    fn secret_delete_that_may_be_a_dry_run_is_kept_and_says_so() {
        let maybe = event(&json!({
            "level": "Metadata",
            "verb": "delete",
            "requestURI": "/api/v1/namespaces/shop/secrets/db?dryRun=All",
            "objectRef": {"resource": "secrets", "namespace": "shop", "name": "db"},
            "requestObject": null,
            "responseObject": null
        }));
        let Some(Found::Secret(change)) = read(maybe, "kind") else {
            panic!("expected a Secret change")
        };
        assert_eq!(
            change.summary,
            "Secret shop/db: deleted, unless it was the dry run its request asked for"
        );
    }

    #[test]
    fn credential_shaped_audit_id_and_name_still_give_a_storable_key() {
        let secret = event(&json!({
            "level": "Metadata",
            "verb": "create",
            "auditID": "glpat-aaaaaaaaaaaaaaaaaaaaaaaa",
            "objectRef": {"resource": "secrets", "namespace": "shop",
                "name": "xoxb-aaaaaaaaaaaaaaaa"},
            "responseObject": null
        }));
        let Some(Found::Secret(change)) = read(secret, "kind") else {
            panic!("expected a Secret change")
        };
        assert!(
            tidemark_core::Redactor::builtin()
                .check_identity("raw_ref", &change.raw_ref)
                .is_ok(),
            "{}",
            change.raw_ref
        );
    }

    #[test]
    fn update_without_write_times_names_no_one() {
        let mut json = event_json(&json!({}));
        json["responseObject"]["metadata"]["managedFields"] = json!([]);
        let parsed: AuditEvent = serde_json::from_value(json).unwrap();
        assert_eq!(read(parsed, "kind"), None);
    }

    #[test]
    fn any_request_body_shape_still_parses() {
        for body in [
            json!([{"op": "replace", "path": "/spec/replicas", "value": 3}]),
            json!({"dryRun": "All"}),
            json!({"dryRun": [1, 2]}),
            json!("text"),
        ] {
            let parsed: AuditEvent =
                serde_json::from_value(event_json(&json!({ "requestObject": body }))).unwrap();
            assert!(
                matches!(read(parsed, "kind"), Some(Found::Actor(_))),
                "{body}"
            );
        }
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

    /// A scale's response is a Scale: a resourceVersion and no managed fields.
    fn scale_event(spec: &Value) -> AuditEvent {
        let mut json = event_json(&json!({"objectRef": {"resource": "deployments",
            "subresource": "scale", "namespace": "shop", "name": "payments", "apiGroup": "apps"},
            "requestURI": "/apis/apps/v1/namespaces/shop/deployments/payments/scale"}));
        json["responseObject"] = json!({"kind": "Scale", "apiVersion": "autoscaling/v1",
            "metadata": {"name": "payments", "namespace": "shop", "resourceVersion": "812"},
            "spec": spec, "status": {"replicas": 1}});
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn scale_sends_the_replicas_it_asked_for() {
        let found = read(scale_event(&json!({"replicas": 2})), "kind");
        assert_eq!(
            found,
            Some(Found::Actor(Attribution {
                raw_ref: "k8s:kind/Deployment/shop/payments/812".into(),
                actor: "kubernetes-admin".into(),
                replicas: Some(2),
            }))
        );
        let Some(Found::Actor(attribution)) = found else {
            unreachable!()
        };
        assert_eq!(serde_json::to_value(&attribution).unwrap()["replicas"], 2);
    }

    #[test]
    fn scale_without_a_replica_count_names_nobody() {
        assert_eq!(read(scale_event(&json!({})), "kind"), None);
    }

    #[test]
    fn other_actors_send_no_replicas_and_no_spec_is_kept() {
        let parsed = event(&json!({}));
        assert!(
            !format!("{parsed:?}").contains("payments:1.43"),
            "{parsed:?}"
        );
        let Some(Found::Actor(attribution)) = read(parsed, "kind") else {
            panic!("expected an actor")
        };
        let sent = serde_json::to_value(&attribution).unwrap();
        assert!(sent.get("replicas").is_none(), "{sent}");
    }
}
