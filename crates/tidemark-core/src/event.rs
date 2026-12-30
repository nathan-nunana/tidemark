use std::fmt;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use ulid::Ulid;

/// The system a change was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Kubernetes,
    Cloudtrail,
    Gitlab,
    Github,
    Terraform,
    Argocd,
    Flux,
    Helm,
}

/// What sort of change it was. Ranking boosts `Iam`, `Network`, `Config` and `Infra`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Deploy,
    Config,
    Scale,
    Iam,
    Network,
    Secret,
    Infra,
}

impl Kind {
    /// The rule-set risk of a change of this kind, shared by every source.
    #[must_use]
    pub fn risk(self) -> Risk {
        Risk(match self {
            Kind::Scale => 10,
            Kind::Deploy => 40,
            Kind::Config | Kind::Infra => 50,
            Kind::Network => 60,
            Kind::Iam | Kind::Secret => 80,
        })
    }
}

/// How risky a kind of change is, from 0 to 100, as set by rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct Risk(u8);

impl Risk {
    pub const MAX: u8 = 100;

    #[must_use]
    pub fn get(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for Risk {
    type Error = RiskOutOfRange;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        if value <= Self::MAX {
            Ok(Self(value))
        } else {
            Err(RiskOutOfRange(value))
        }
    }
}

impl From<Risk> for u8 {
    fn from(risk: Risk) -> Self {
        risk.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RiskOutOfRange(pub u8);

impl fmt::Display for RiskOutOfRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "risk must be between 0 and {}, got {}",
            Risk::MAX,
            self.0
        )
    }
}

impl std::error::Error for RiskOutOfRange {}

/// The resource a change applied to. Kubernetes changes fill the cluster
/// fields and AWS changes fill the account fields; neither needs the other.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aws_account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arn: Option<String>,
}

/// One change from one source, after normalisation and redaction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangeEvent {
    pub id: Ulid,
    #[serde(with = "time::serde::rfc3339")]
    pub occurred_at: OffsetDateTime,
    /// When Tidemark received the event. A gap from `occurred_at` marks a late event.
    #[serde(with = "time::serde::rfc3339")]
    pub observed_at: OffsetDateTime,
    pub source: Source,
    pub kind: Kind,
    /// Free-form verb from the source, such as `update`, `create` or `rollback`.
    pub action: String,
    /// User, role ARN or service account. `unknown` when the source cannot say,
    /// such as Kubernetes without audit logs; never a guess.
    pub actor: String,
    pub target: Target,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    pub summary: String,
    /// JSON patch of the change. Sensitive values appear only as "changed".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<serde_json::Value>,
    pub risk: Risk,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
    /// Pointer to the original event; Tidemark does not keep a copy.
    pub raw_ref: String,
    /// Commit SHAs, image digests or pipeline IDs. Events that share any one
    /// join the same change set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revisions: Vec<String>,
    /// Found after the fact, so `occurred_at` may be only when it was found.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub found_late: bool,
    pub change_set_id: Ulid,
}

impl ChangeEvent {
    /// How long after the change Tidemark heard about it.
    #[must_use]
    pub fn delay(&self) -> time::Duration {
        self.observed_at - self.occurred_at
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    fn sample() -> ChangeEvent {
        ChangeEvent {
            id: Ulid::nil(),
            occurred_at: datetime!(2026-12-30 02:14:07 UTC),
            observed_at: datetime!(2026-12-30 02:19:07 UTC),
            source: Source::Cloudtrail,
            kind: Kind::Network,
            action: "update".into(),
            actor: "arn:aws:iam::123456789012:role/deploy".into(),
            target: Target {
                aws_account: Some("123456789012".into()),
                region: Some("eu-west-1".into()),
                arn: Some("arn:aws:ec2:eu-west-1:123456789012:security-group/sg-0abc".into()),
                ..Target::default()
            },
            service: Some("orders-db".into()),
            summary: "ingress 5432 removed from sg-0abc".into(),
            diff: None,
            risk: Risk::try_from(80).unwrap(),
            links: vec![],
            raw_ref: "cloudtrail:0f1e2d3c".into(),
            revisions: Vec::new(),
            found_late: false,
            change_set_id: Ulid::nil(),
        }
    }

    #[test]
    fn round_trips_through_json() {
        let event = sample();
        let json = serde_json::to_string(&event).unwrap();
        let back: ChangeEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(back, event);
    }

    #[test]
    fn serialises_enums_and_times_in_wire_format() {
        let json = serde_json::to_value(sample()).unwrap();
        assert_eq!(json["source"], "cloudtrail");
        assert_eq!(json["kind"], "network");
        assert_eq!(json["occurred_at"], "2026-12-30T02:14:07Z");
        assert!(json.get("diff").is_none());
    }

    #[test]
    fn reports_delay_between_change_and_receipt() {
        assert_eq!(sample().delay(), time::Duration::minutes(5));
    }

    #[test]
    fn rejects_risk_above_100() {
        assert_eq!(Risk::try_from(101), Err(RiskOutOfRange(101)));
        let err = serde_json::from_str::<Risk>("101").unwrap_err();
        assert!(err.to_string().contains("between 0 and 100"));
    }
}
