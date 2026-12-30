use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use time::{OffsetDateTime, UtcOffset};
use ulid::Ulid;

use crate::{ChangeEvent, Kind, Risk, Source, Target};

/// A change as a collector sends it. The server sets `id`, `observed_at` and
/// `change_set_id`, so a payload that carries them is rejected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IncomingChange {
    /// Always UTC. Converted when parsed, so a far-future offset fails here
    /// rather than overflowing later.
    #[serde(
        serialize_with = "time::serde::rfc3339::serialize",
        deserialize_with = "utc_rfc3339"
    )]
    pub occurred_at: OffsetDateTime,
    pub source: Source,
    pub kind: Kind,
    pub action: String,
    pub actor: String,
    pub target: Target,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<serde_json::Value>,
    pub risk: Risk,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
    pub raw_ref: String,
    /// Exact IDs this change shares with related ones: a commit SHA, an
    /// image digest (`sha256:...`), a pipeline (`gitlab-pipeline:<host>/<id>`)
    /// or an Argo CD sync (`argocd-sync:<cluster>/<namespace>/<app>/<started>`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revisions: Vec<String>,
    /// The collector found the change after the fact, for example when it
    /// came back online, so `occurred_at` may be only when it was found.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub found_late: bool,
}

fn utc_rfc3339<'de, D: Deserializer<'de>>(deserializer: D) -> Result<OffsetDateTime, D::Error> {
    let parsed = time::serde::rfc3339::deserialize(deserializer)?;
    // RFC 3339 can only write years 0000 to 9999, so a UTC time outside that
    // range could be stored but never served back.
    parsed
        .checked_to_offset(UtcOffset::UTC)
        .filter(|utc| (0..=9999).contains(&utc.year()))
        .ok_or_else(|| {
            D::Error::custom(format!(
                "{parsed} is outside the supported range once converted to UTC"
            ))
        })
}

impl ChangeEvent {
    /// Accepts a collector's change. `observed_at` is the server's clock and is
    /// converted to UTC; `occurred_at` already is.
    #[must_use]
    pub fn from_incoming(
        incoming: IncomingChange,
        id: Ulid,
        observed_at: OffsetDateTime,
        change_set_id: Ulid,
    ) -> Self {
        Self {
            id,
            occurred_at: incoming.occurred_at,
            observed_at: observed_at.to_offset(UtcOffset::UTC),
            source: incoming.source,
            kind: incoming.kind,
            action: incoming.action,
            actor: incoming.actor,
            target: incoming.target,
            service: incoming.service,
            summary: incoming.summary,
            diff: incoming.diff,
            risk: incoming.risk,
            links: incoming.links,
            raw_ref: incoming.raw_ref,
            revisions: incoming.revisions,
            found_late: incoming.found_late,
            change_set_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    const PAYLOAD: &str = r#"{
        "occurred_at": "2026-12-30T03:14:07+01:00",
        "source": "kubernetes",
        "kind": "deploy",
        "action": "update",
        "actor": "unknown",
        "target": {"cluster": "prod-eu-1", "namespace": "shop"},
        "summary": "image web:1.42 → web:1.43",
        "risk": 40,
        "raw_ref": "k8s:shop/deployment/web@812"
    }"#;

    #[test]
    fn deserialises_agent_payload() {
        let incoming: IncomingChange = serde_json::from_str(PAYLOAD).unwrap();
        assert_eq!(incoming.source, Source::Kubernetes);
        assert_eq!(incoming.kind, Kind::Deploy);
        assert_eq!(incoming.actor, "unknown");
        assert_eq!(incoming.target.cluster.as_deref(), Some("prod-eu-1"));
        assert_eq!(incoming.target.namespace.as_deref(), Some("shop"));
        assert_eq!(incoming.risk.get(), 40);
        assert!(incoming.diff.is_none());
        assert!(incoming.links.is_empty());
    }

    #[test]
    fn normalises_occurred_at_to_utc() {
        let incoming: IncomingChange = serde_json::from_str(PAYLOAD).unwrap();
        let event = ChangeEvent::from_incoming(
            incoming,
            Ulid::nil(),
            datetime!(2026-12-30 03:20:00 +01:00),
            Ulid::nil(),
        );
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["occurred_at"], "2026-12-30T02:14:07Z");
        assert_eq!(json["observed_at"], "2026-12-30T02:20:00Z");
    }

    #[test]
    fn found_late_defaults_to_false() {
        let incoming: IncomingChange = serde_json::from_str(PAYLOAD).unwrap();
        assert!(!incoming.found_late);
        let json = serde_json::to_value(&incoming).unwrap();
        assert!(json.get("found_late").is_none());
    }

    #[test]
    fn rejects_unknown_fields() {
        let with_server_field =
            PAYLOAD.replacen('{', r#"{"change_set_id": "01JH0000000000000000000000","#, 1);
        let err = serde_json::from_str::<IncomingChange>(&with_server_field).unwrap_err();
        assert!(err.to_string().contains("change_set_id"), "{err}");
    }
    #[test]
    fn rejects_timestamps_outside_utc_range() {
        for ts in ["9999-12-31T23:59:59-01:00", "0000-01-01T00:00:00+01:00"] {
            let payload = PAYLOAD.replace("2026-12-30T03:14:07+01:00", ts);
            let err = serde_json::from_str::<IncomingChange>(&payload).unwrap_err();
            assert!(
                err.to_string().contains("outside the supported range"),
                "{ts}: {err}"
            );
        }
    }

    #[test]
    fn stores_occurred_at_in_utc_on_parse() {
        let incoming: IncomingChange = serde_json::from_str(PAYLOAD).unwrap();
        assert_eq!(incoming.occurred_at, datetime!(2026-12-30 02:14:07 UTC));
        assert!(incoming.occurred_at.offset().is_utc());
    }
}
