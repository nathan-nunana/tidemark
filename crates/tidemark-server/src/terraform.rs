//! The Terraform collector: an apply, from the JSON of the plan CI applied
//! (`terraform show -json`).
//!
//! Only resource addresses and their actions are read. Attribute values,
//! variables and outputs can hold credentials, so they are never parsed.

use serde::Deserialize;
use serde_json::{Value, json};
use tidemark_core::{Collector, IncomingChange, Kind, Source, Target, commit_sha};
use time::OffsetDateTime;

/// Resources listed in one change's diff. The summary still counts them all.
const MAX_LISTED: usize = 200;

/// The parts of `terraform show -json` this reads.
#[derive(Debug, Deserialize)]
pub struct Plan {
    /// When the plan was made, which tells a redelivered apply apart.
    timestamp: Option<String>,
    #[serde(default)]
    resource_changes: Vec<ResourceChange>,
}

#[derive(Debug, Deserialize)]
struct ResourceChange {
    address: String,
    change: Actions,
}

#[derive(Debug, Deserialize)]
struct Actions {
    actions: Vec<String>,
}

/// What CI says about the apply, beside the plan.
#[derive(Debug, Default, Deserialize)]
pub struct Context {
    pub workspace: Option<String>,
    /// The AWS account the apply changed, so teams that cover it see it.
    pub aws_account: Option<String>,
    pub commit: Option<String>,
    /// A web address for the CI run; GitLab's also joins its pipeline.
    pub pipeline_url: Option<String>,
    pub user: Option<String>,
}

pub struct Apply {
    pub plan: Plan,
    pub context: Context,
}

#[derive(Debug, Default)]
pub struct Terraform;

impl Collector for Terraform {
    type Record = Apply;
    const SOURCE: Source = Source::Terraform;

    fn collect(&mut self, apply: Apply, now: OffsetDateTime) -> Vec<IncomingChange> {
        applied(apply, now).into_iter().collect()
    }
}

/// What an apply did to one resource, in the words of `terraform plan`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Create,
    Update,
    Replace,
    Delete,
}

impl Action {
    /// `None` for no-ops and data source reads, which change nothing.
    fn of(actions: &[String]) -> Option<Self> {
        let has = |name: &str| actions.iter().any(|a| a == name);
        match (has("create"), has("delete"), has("update")) {
            (true, true, _) => Some(Self::Replace),
            (true, false, _) => Some(Self::Create),
            (false, true, _) => Some(Self::Delete),
            (false, false, true) => Some(Self::Update),
            (false, false, false) => None,
        }
    }

    /// The resource as one JSON Patch operation, the diff shape Replay shows.
    fn patch(self, address: &str) -> Value {
        let path = format!("/{}", address.replace('~', "~0").replace('/', "~1"));
        match self {
            Self::Create => json!({"op": "add", "path": path, "value": "created"}),
            Self::Update => json!({"op": "replace", "path": path, "value": "updated"}),
            Self::Replace => json!({"op": "replace", "path": path, "value": "replaced"}),
            Self::Delete => json!({"op": "remove", "path": path}),
        }
    }
}

fn applied(apply: Apply, now: OffsetDateTime) -> Option<IncomingChange> {
    let Apply { plan, context } = apply;
    let resources: Vec<(String, Action)> = plan
        .resource_changes
        .into_iter()
        .filter_map(|rc| Action::of(&rc.change.actions).map(|action| (rc.address, action)))
        .collect();
    // An apply that changed nothing is not a change.
    if resources.is_empty() {
        return None;
    }
    let count = |of: &[Action]| resources.iter().filter(|(_, a)| of.contains(a)).count();
    // Terraform counts a replacement once as an add and once as a destroy.
    let add = count(&[Action::Create, Action::Replace]);
    let change = count(&[Action::Update]);
    let destroy = count(&[Action::Delete, Action::Replace]);
    let workspace = clean(context.workspace);
    let into = workspace
        .as_deref()
        .map(|w| format!(" to {w}"))
        .unwrap_or_default();
    let pipeline = context.pipeline_url.as_deref().and_then(gitlab_pipeline);
    let revisions = context
        .commit
        .as_deref()
        .and_then(commit_sha)
        .into_iter()
        .chain(pipeline)
        .collect();
    let aws_account = clean(context.aws_account);
    let raw_ref = format!(
        "terraform:{}/{}/{}",
        aws_account.as_deref().unwrap_or_default(),
        workspace.as_deref().unwrap_or_default(),
        plan.timestamp
            .unwrap_or_else(|| now.unix_timestamp_nanos().to_string()),
    );
    Some(IncomingChange {
        occurred_at: now,
        source: Terraform::SOURCE,
        kind: Kind::Infra,
        action: "apply".to_owned(),
        // CI names who started the run; without one, never guess.
        actor: clean(context.user).unwrap_or_else(|| "unknown".to_owned()),
        target: Target {
            resource_type: Some("workspace".to_owned()),
            name: workspace,
            aws_account,
            ..Target::default()
        },
        service: None,
        summary: format!("Apply{into}: {add} to add, {change} to change, {destroy} to destroy"),
        diff: Some(Value::Array(
            resources
                .iter()
                .take(MAX_LISTED)
                .map(|(address, action)| action.patch(address))
                .collect(),
        )),
        risk: Kind::Infra.risk(),
        links: context
            .pipeline_url
            .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
            .into_iter()
            .collect(),
        raw_ref,
        revisions,
        found_late: false,
    })
}

fn clean(text: Option<String>) -> Option<String> {
    text.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty())
}

/// `gitlab-pipeline:<host>/<project path>/<id>` from a GitLab pipeline's web
/// address, as the GitLab collector names the same pipeline.
fn gitlab_pipeline(url: &str) -> Option<String> {
    let (host, project, id) = pipeline_parts(url)?;
    Some(crate::gitlab::pipeline_ref(host, project, id))
}

/// The host, project path and pipeline ID in a pipeline's web address.
pub fn pipeline_parts(url: &str) -> Option<(&str, &str, &str)> {
    let rest = url.trim().split_once("://")?.1;
    let (host, path) = rest.split_once('/')?;
    let (project, id) = path.trim_end_matches('/').rsplit_once("/-/pipelines/")?;
    (!project.is_empty() && !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        .then_some((host, project, id))
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::json;
    use time::macros::datetime;

    use super::*;

    const NOW: OffsetDateTime = datetime!(2026-12-30 12:00 UTC);
    pub(crate) const SHA: &str = "279484c09fbe69ededfced8c1bb6e6d24616b468";

    /// A trimmed `terraform show -json`, with the values that must never be read.
    pub(crate) fn plan_json() -> Value {
        json!({
            "format_version": "1.2",
            "terraform_version": "1.9.8",
            "timestamp": "2026-12-30T11:58:02Z",
            "variables": {"db_password": {"value": "hunter2-variable"}},
            "resource_changes": [
                {
                    "address": "aws_security_group.db",
                    "type": "aws_security_group",
                    "change": {"actions": ["update"], "before": {}, "after": {"description": "db"}}
                },
                {
                    "address": "aws_db_instance.orders",
                    "change": {
                        "actions": ["delete", "create"],
                        "after": {"password": "hunter2-attribute"},
                        "after_sensitive": {"password": true}
                    }
                },
                {"address": "aws_s3_bucket.logs[\"eu/west\"]", "change": {"actions": ["create"]}},
                {"address": "aws_iam_role.old", "change": {"actions": ["delete"]}},
                {"address": "data.aws_caller_identity.me", "change": {"actions": ["read"]}},
                {"address": "aws_vpc.main", "change": {"actions": ["no-op"]}}
            ],
            "output_changes": {"token": {"after": "hunter2-output"}}
        })
    }

    fn collect(plan: Value, context: Context) -> Vec<IncomingChange> {
        let plan = serde_json::from_value(plan).unwrap();
        Terraform.collect(Apply { plan, context }, NOW)
    }

    #[test]
    fn an_apply_counts_like_terraform_and_lists_addresses() {
        let context = Context {
            workspace: Some("prod".into()),
            aws_account: Some("111122223333".into()),
            commit: Some(SHA.to_uppercase()),
            pipeline_url: Some(
                "https://GitLab.example.com:8443/infra/live/-/pipelines/9113".into(),
            ),
            user: Some("ama".into()),
        };
        let [change] = collect(plan_json(), context).try_into().unwrap();
        assert_eq!(
            change.summary,
            "Apply to prod: 2 to add, 1 to change, 2 to destroy"
        );
        assert_eq!(change.source, Source::Terraform);
        assert_eq!(change.kind, Kind::Infra);
        assert_eq!(change.actor, "ama");
        assert_eq!(change.target.name.as_deref(), Some("prod"));
        assert_eq!(change.target.aws_account.as_deref(), Some("111122223333"));
        assert_eq!(
            change.revisions,
            [
                SHA.to_owned(),
                "gitlab-pipeline:gitlab.example.com:8443/infra/live/9113".to_owned()
            ]
        );
        assert_eq!(
            change.raw_ref,
            "terraform:111122223333/prod/2026-12-30T11:58:02Z"
        );
        assert_eq!(
            change.diff.unwrap(),
            json!([
                {"op": "replace", "path": "/aws_security_group.db", "value": "updated"},
                {"op": "replace", "path": "/aws_db_instance.orders", "value": "replaced"},
                {"op": "add", "path": "/aws_s3_bucket.logs[\"eu~1west\"]", "value": "created"},
                {"op": "remove", "path": "/aws_iam_role.old"}
            ])
        );
    }

    #[test]
    fn values_from_the_plan_are_never_kept() {
        let [change] = collect(plan_json(), Context::default()).try_into().unwrap();
        let stored = serde_json::to_string(&change).unwrap();
        assert!(!stored.contains("hunter2"), "{stored}");
    }

    #[test]
    fn without_a_user_the_actor_is_unknown() {
        let context = Context {
            user: Some("  ".into()),
            ..Context::default()
        };
        let [change] = collect(plan_json(), context).try_into().unwrap();
        assert_eq!(change.actor, "unknown");
        assert_eq!(change.summary, "Apply: 2 to add, 1 to change, 2 to destroy");
        assert!(change.revisions.is_empty());
    }

    #[test]
    fn an_apply_that_changed_nothing_is_not_a_change() {
        let plan = json!({"resource_changes": [
            {"address": "aws_vpc.main", "change": {"actions": ["no-op"]}}
        ]});
        assert!(collect(plan, Context::default()).is_empty());
        assert!(collect(json!({}), Context::default()).is_empty());
    }

    #[test]
    fn only_gitlab_pipeline_addresses_name_a_pipeline() {
        assert_eq!(
            gitlab_pipeline("https://gitlab.example.com/a/b/-/pipelines/12/"),
            Some("gitlab-pipeline:gitlab.example.com/a/b/12".into())
        );
        for not in [
            "https://github.com/a/b/actions/runs/12",
            "https://gitlab.example.com/a/b/-/pipelines/",
            "https://gitlab.example.com/a/b/-/pipelines/12x",
            "gitlab.example.com/a/b/-/pipelines/12",
        ] {
            assert_eq!(gitlab_pipeline(not), None, "{not}");
        }
    }
}
