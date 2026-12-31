//! The CloudTrail collector: AWS write calls, as EventBridge delivers them to
//! Tidemark's SQS queue.
//!
//! Request parameters are read only for a few identifying names and never
//! stored, because they can hold user data, environment variables or policy
//! text.

use serde::Deserialize;
use serde_json::Value;
use tidemark_core::{Collector, IncomingChange, Kind, Source, Target};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

/// The detail-type EventBridge gives a CloudTrail API call.
const API_CALL: &str = "AWS API Call via CloudTrail";

/// The start of every AWS service's event source. `PutEvents` refuses it, so
/// an event with it came from AWS, not from someone who can put custom events.
const AWS_SOURCE: &str = "aws.";

/// Request keys that name what a call changed, in the order they are tried.
const NAME_KEYS: &[&str] = &[
    "groupId",
    "roleName",
    "userName",
    "policyArn",
    "instanceProfileName",
    "vpcId",
    "subnetId",
    "routeTableId",
    "networkAclId",
    "internetGatewayId",
    "natGatewayId",
    "vpcEndpointId",
    "loadBalancerArn",
    "targetGroupArn",
    "listenerArn",
    "loadBalancerName",
    "hostedZoneId",
    "dBParameterGroupName",
    "dBClusterParameterGroupName",
    "dBInstanceIdentifier",
    "dBClusterIdentifier",
    "functionName",
    "secretId",
    "autoScalingGroupName",
    "service",
    "repositoryName",
    "clusterName",
    "bucketName",
    "keyId",
    "groupName",
    "policyName",
    "name",
];
/// Longest request value used as a name; longer ones are likely not names.
const MAX_NAME_CHARS: usize = 256;

/// Words in an EC2 call that change the network rather than instances.
const EC2_NETWORK_WORDS: &[&str] = &[
    "SecurityGroup",
    "Vpc",
    "Subnet",
    "Route",
    "NetworkAcl",
    "NetworkInterface",
    "Address",
    "Gateway",
    "VpnConnection",
    "Endpoint",
    "PrefixList",
    "Peering",
];

/// An EventBridge event as it arrives in the queue.
#[derive(Debug, Deserialize)]
pub struct Envelope {
    #[serde(rename = "detail-type")]
    detail_type: String,
    #[serde(default)]
    source: String,
    account: Option<String>,
    detail: Value,
}

/// The CloudTrail record in an API call's `detail`, with only the fields
/// Tidemark reads.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    #[serde(rename = "eventID")]
    event_id: String,
    event_name: String,
    event_source: String,
    event_time: Option<String>,
    aws_region: String,
    recipient_account_id: Option<String>,
    read_only: Option<bool>,
    event_type: Option<String>,
    error_code: Option<String>,
    user_identity: Option<UserIdentity>,
    request_parameters: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserIdentity {
    arn: Option<String>,
    invoked_by: Option<String>,
}

impl Envelope {
    /// A CloudTrail record read from somewhere other than EventBridge, such
    /// as `LookupEvents`, wrapped as EventBridge would deliver it.
    pub fn api_call(record: Value) -> Self {
        Self {
            detail_type: API_CALL.to_owned(),
            // CloudTrail's own API returned it, so it is AWS's record.
            source: "aws.cloudtrail".to_owned(),
            account: None,
            detail: record,
        }
    }
}

#[derive(Debug, Default)]
pub struct Cloudtrail;

impl Collector for Cloudtrail {
    type Record = Envelope;
    const SOURCE: Source = Source::Cloudtrail;

    fn collect(&mut self, envelope: Envelope, now: OffsetDateTime) -> Vec<IncomingChange> {
        // A custom event can copy the detail-type and write any caller, call
        // and account into its detail; only AWS can send an `aws.` source.
        if envelope.detail_type != API_CALL || !envelope.source.starts_with(AWS_SOURCE) {
            return Vec::new();
        }
        let Ok(record) = serde_json::from_value::<Record>(envelope.detail) else {
            return Vec::new();
        };
        let failed = record.error_code.is_some();
        let call = record
            .event_type
            .as_deref()
            .is_none_or(|t| t == "AwsApiCall");
        if failed || !call || record.read_only == Some(true) {
            return Vec::new();
        }
        vec![change(record, envelope.account, now)]
    }
}

fn change(record: Record, envelope_account: Option<String>, now: OffsetDateTime) -> IncomingChange {
    let service = record
        .event_source
        .strip_suffix(".amazonaws.com")
        .unwrap_or(&record.event_source)
        .to_owned();
    let action = without_api_version(&record.event_name).to_owned();
    let kind = kind(&service, &action);
    let account = record.recipient_account_id.or(envelope_account);
    let name = record.request_parameters.as_ref().and_then(name);
    let summary = match &name {
        Some(name) => format!("{action} on {name}"),
        None => format!("{action} in {service}"),
    };
    let region = record.aws_region;
    let link = format!(
        "https://{region}.console.aws.amazon.com/cloudtrailv2/home?region={region}#/events/{}",
        record.event_id
    );
    IncomingChange {
        occurred_at: record
            .event_time
            .as_deref()
            .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
            .and_then(|t| t.checked_to_offset(UtcOffset::UTC))
            .filter(|t| (0..=9999).contains(&t.year()))
            .unwrap_or(now),
        source: Cloudtrail::SOURCE,
        kind,
        action,
        actor: actor(record.user_identity),
        raw_ref: format!(
            "cloudtrail:{}/{region}/{}",
            account.as_deref().unwrap_or("unknown"),
            record.event_id
        ),
        target: Target {
            resource_type: Some(service),
            name,
            aws_account: account,
            region: Some(region),
            ..Target::default()
        },
        service: None,
        summary,
        diff: None,
        risk: kind.risk(),
        links: vec![link],
        revisions: Vec::new(),
        found_late: false,
    }
}

/// The caller's ARN, which for an assumed role names the role and the
/// session. An AWS service acting on its own has only `invokedBy`.
fn actor(identity: Option<UserIdentity>) -> String {
    identity
        .and_then(|i| i.arn.or(i.invoked_by))
        .filter(|actor| !actor.trim().is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

fn name(parameters: &Value) -> Option<String> {
    NAME_KEYS.iter().find_map(|key| {
        parameters
            .get(key)?
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty() && name.chars().count() <= MAX_NAME_CHARS)
            .map(str::to_owned)
    })
}

/// Some services add their API version to the event name, as Lambda's
/// `UpdateFunctionCode20150331v2` does.
fn without_api_version(name: &str) -> &str {
    let trimmed = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == 'v');
    let digits = name[trimmed.len()..]
        .chars()
        .filter(char::is_ascii_digit)
        .count();
    if digits >= 8 { trimmed } else { name }
}

fn kind(service: &str, action: &str) -> Kind {
    match service {
        "iam" | "sso" | "sso-directory" | "identitystore" | "organizations" | "kms" | "sts" => {
            Kind::Iam
        }
        "ec2" if EC2_NETWORK_WORDS.iter().any(|word| action.contains(word)) => Kind::Network,
        "elasticloadbalancing"
        | "route53"
        | "waf"
        | "waf-regional"
        | "wafv2"
        | "network-firewall"
        | "globalaccelerator"
        | "shield" => Kind::Network,
        "secretsmanager" => Kind::Secret,
        "ssm" | "appconfig" => Kind::Config,
        "rds" if action.contains("ParameterGroup") => Kind::Config,
        "lambda" if action.starts_with("UpdateFunctionCode") => Kind::Deploy,
        "lambda" if action.contains("FunctionConfiguration") => Kind::Config,
        "ecs" if action.ends_with("Service") => Kind::Deploy,
        "ecr" if action == "PutImage" => Kind::Deploy,
        "autoscaling" | "application-autoscaling"
            if [
                "Capacity",
                "AutoScalingGroup",
                "ScalingPolicy",
                "ScalableTarget",
            ]
            .iter()
            .any(|word| action.contains(word)) =>
        {
            Kind::Scale
        }
        _ => Kind::Infra,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::{Value, json};
    use time::macros::datetime;

    use super::*;

    const NOW: OffsetDateTime = datetime!(2026-12-30 12:00 UTC);

    /// A security group edit as EventBridge delivers it, trimmed.
    pub(crate) fn security_group_edit() -> Value {
        json!({
            "version": "0",
            "id": "6a7e8feb-b491-4cf7-a9f1-bf3703467718",
            "detail-type": "AWS API Call via CloudTrail",
            "source": "aws.ec2",
            "account": "111122223333",
            "time": "2026-12-30T09:14:12Z",
            "region": "eu-west-1",
            "resources": [],
            "detail": {
                "eventVersion": "1.11",
                "userIdentity": {
                    "type": "AssumedRole",
                    "principalId": "AROAEXAMPLE:ama@example.com",
                    "arn": "arn:aws:sts::111122223333:assumed-role/PlatformAdmin/ama@example.com",
                    "accountId": "111122223333",
                    "sessionContext": {
                        "sessionIssuer": {
                            "type": "Role",
                            "arn": "arn:aws:iam::111122223333:role/PlatformAdmin"
                        }
                    }
                },
                "eventTime": "2026-12-30T09:14:07Z",
                "eventSource": "ec2.amazonaws.com",
                "eventName": "RevokeSecurityGroupIngress",
                "awsRegion": "eu-west-1",
                "sourceIPAddress": "203.0.113.10",
                "requestParameters": {
                    "groupId": "sg-0a1b2c3d4e5f",
                    "ipPermissions": {"items": [{"fromPort": 5432, "toPort": 5432}]}
                },
                "responseElements": {"_return": true},
                "eventID": "c5e1a7a2-4f0b-4d3c-9a77-0f2b1f3e4d5c",
                "readOnly": false,
                "eventType": "AwsApiCall",
                "managementEvent": true,
                "recipientAccountId": "111122223333",
                "eventCategory": "Management"
            }
        })
    }

    fn collect(body: Value) -> Vec<IncomingChange> {
        let envelope: Envelope = serde_json::from_value(body).unwrap();
        Cloudtrail.collect(envelope, NOW)
    }

    #[test]
    fn a_custom_event_dressed_as_cloudtrail_is_ignored() {
        for source in ["custom", "myapp.aws.ec2", ""] {
            let mut event = security_group_edit();
            event["source"] = json!(source);
            assert!(collect(event).is_empty(), "{source:?}");
        }
        let mut event = security_group_edit();
        event.as_object_mut().unwrap().remove("source");
        assert!(collect(event).is_empty());
    }

    #[test]
    fn security_group_edit_names_the_role_that_made_it() {
        let [change] = collect(security_group_edit()).try_into().unwrap();
        assert_eq!(change.source, Source::Cloudtrail);
        assert_eq!(change.kind, Kind::Network);
        assert_eq!(change.risk, Kind::Network.risk());
        assert_eq!(
            change.actor,
            "arn:aws:sts::111122223333:assumed-role/PlatformAdmin/ama@example.com"
        );
        assert_eq!(change.action, "RevokeSecurityGroupIngress");
        assert_eq!(
            change.summary,
            "RevokeSecurityGroupIngress on sg-0a1b2c3d4e5f"
        );
        assert_eq!(change.occurred_at, datetime!(2026-12-30 09:14:07 UTC));
        assert_eq!(change.target.aws_account.as_deref(), Some("111122223333"));
        assert_eq!(change.target.region.as_deref(), Some("eu-west-1"));
        assert_eq!(change.target.resource_type.as_deref(), Some("ec2"));
        assert_eq!(
            change.raw_ref,
            "cloudtrail:111122223333/eu-west-1/c5e1a7a2-4f0b-4d3c-9a77-0f2b1f3e4d5c"
        );
        assert_eq!(
            change.links,
            [
                "https://eu-west-1.console.aws.amazon.com/cloudtrailv2/home?region=eu-west-1#/events/c5e1a7a2-4f0b-4d3c-9a77-0f2b1f3e4d5c"
            ]
        );
    }

    #[test]
    fn request_parameters_are_never_stored() {
        let [change] = collect(security_group_edit()).try_into().unwrap();
        let stored = serde_json::to_string(&change).unwrap();
        assert!(change.diff.is_none());
        assert!(!stored.contains("5432"), "{stored}");
    }

    #[test]
    fn reads_failures_and_other_events_are_ignored() {
        let mut read = security_group_edit();
        read["detail"]["readOnly"] = json!(true);
        assert!(collect(read).is_empty());

        let mut denied = security_group_edit();
        denied["detail"]["errorCode"] = json!("Client.UnauthorizedOperation");
        assert!(collect(denied).is_empty());

        let mut console = security_group_edit();
        console["detail"]["eventType"] = json!("AwsConsoleSignIn");
        assert!(collect(console).is_empty());

        let mut other = security_group_edit();
        other["detail-type"] = json!("EC2 Instance State-change Notification");
        assert!(collect(other).is_empty());

        let mut odd = security_group_edit();
        odd["detail"] = json!({"eventName": "x"});
        assert!(collect(odd).is_empty());
    }

    #[test]
    fn service_principal_without_arn_uses_invoked_by() {
        let mut body = security_group_edit();
        body["detail"]["userIdentity"] =
            json!({"type": "AWSService", "invokedBy": "autoscaling.amazonaws.com"});
        let [change] = collect(body).try_into().unwrap();
        assert_eq!(change.actor, "autoscaling.amazonaws.com");

        let mut nobody = security_group_edit();
        nobody["detail"]
            .as_object_mut()
            .unwrap()
            .remove("userIdentity");
        let [change] = collect(nobody).try_into().unwrap();
        assert_eq!(change.actor, "unknown");
    }

    #[test]
    fn kinds_follow_the_service() {
        for (service, action, want) in [
            ("iam", "AttachRolePolicy", Kind::Iam),
            ("kms", "PutKeyPolicy", Kind::Iam),
            ("ec2", "AuthorizeSecurityGroupIngress", Kind::Network),
            ("ec2", "CreateRoute", Kind::Network),
            ("ec2", "RunInstances", Kind::Infra),
            ("wafv2", "UpdateWebACL", Kind::Network),
            ("elasticloadbalancing", "ModifyListener", Kind::Network),
            ("secretsmanager", "PutSecretValue", Kind::Secret),
            ("rds", "ModifyDBParameterGroup", Kind::Config),
            ("rds", "ModifyDBInstance", Kind::Infra),
            ("ssm", "PutParameter", Kind::Config),
            ("lambda", "UpdateFunctionCode", Kind::Deploy),
            ("lambda", "UpdateFunctionConfiguration", Kind::Config),
            ("ecs", "UpdateService", Kind::Deploy),
            ("ecr", "PutImage", Kind::Deploy),
            ("autoscaling", "SetDesiredCapacity", Kind::Scale),
            ("s3", "PutBucketPolicy", Kind::Infra),
        ] {
            assert_eq!(kind(service, action), want, "{service} {action}");
        }
    }

    #[test]
    fn api_versions_are_dropped_from_event_names() {
        assert_eq!(
            without_api_version("UpdateFunctionCode20150331v2"),
            "UpdateFunctionCode"
        );
        assert_eq!(
            without_api_version("CreateVpcEndpoint"),
            "CreateVpcEndpoint"
        );
        assert_eq!(without_api_version("PutImage"), "PutImage");

        let mut body = security_group_edit();
        body["detail"]["eventSource"] = json!("lambda.amazonaws.com");
        body["detail"]["eventName"] = json!("UpdateFunctionCode20150331v2");
        body["detail"]["requestParameters"] = json!({"functionName": "checkout-api"});
        let [change] = collect(body).try_into().unwrap();
        assert_eq!(change.kind, Kind::Deploy);
        assert_eq!(change.summary, "UpdateFunctionCode on checkout-api");
    }

    #[test]
    fn call_without_a_known_name_says_where() {
        let mut body = security_group_edit();
        body["detail"]["requestParameters"] = json!({"ipPermissions": {}});
        let [change] = collect(body).try_into().unwrap();
        assert_eq!(change.summary, "RevokeSecurityGroupIngress in ec2");
        assert_eq!(change.target.name, None);
    }
}
