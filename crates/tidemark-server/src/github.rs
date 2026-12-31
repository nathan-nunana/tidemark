//! The GitHub collector: pushes, merged pull requests, finished workflow runs
//! and finished deployments from GitHub's webhooks. Other events are ignored.
//!
//! Each change carries the commit SHA it belongs to, so a push, the run it
//! started and the rollout the agent or Flux applies join one change set.

use serde::Deserialize;
use tidemark_core::{Collector, IncomingChange, Kind, Risk, Source, Target, commit_sha};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

/// A push, merge or run is not a rollout by itself, so it ranks below one.
const PUSH_RISK: u8 = 20;
const MERGE_RISK: u8 = 20;
const RUN_RISK: u8 = 20;
const DEPLOYMENT_RISK: u8 = 40;
/// How much of a head commit's first line a push's summary quotes.
const MAX_MESSAGE_CHARS: usize = 120;

/// A webhook body, told apart by the `X-GitHub-Event` header.
#[derive(Debug)]
pub enum Hook {
    Push(PushHook),
    PullRequest(PullRequestHook),
    WorkflowRun(WorkflowRunHook),
    DeploymentStatus(DeploymentStatusHook),
    Other,
}

impl Hook {
    /// Reads a body as the event GitHub named. `delivery` is the
    /// `X-GitHub-Delivery` ID, which a redelivery keeps.
    pub fn parse(event: &str, delivery: &str, body: &[u8]) -> Result<Self, String> {
        let json = |err: serde_json::Error| format!("not a GitHub webhook: {err}");
        Ok(match event {
            "push" => {
                // Pushing the same commit to a branch again, as a rollback
                // does, is a new push; only the delivery ID tells them apart.
                let valid = !delivery.is_empty()
                    && delivery.len() <= 64
                    && delivery
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-');
                if !valid {
                    return Err("a push needs its X-GitHub-Delivery ID".to_owned());
                }
                let mut push: PushHook = serde_json::from_slice(body).map_err(json)?;
                delivery.clone_into(&mut push.delivery);
                Self::Push(push)
            }
            "pull_request" => Self::PullRequest(serde_json::from_slice(body).map_err(json)?),
            "workflow_run" => Self::WorkflowRun(serde_json::from_slice(body).map_err(json)?),
            "deployment_status" => {
                Self::DeploymentStatus(serde_json::from_slice(body).map_err(json)?)
            }
            _ => Self::Other,
        })
    }
}

#[derive(Debug, Deserialize)]
pub struct PushHook {
    #[serde(rename = "ref")]
    git_ref: String,
    after: String,
    #[serde(default)]
    deleted: bool,
    #[serde(default)]
    forced: bool,
    compare: Option<String>,
    #[serde(default)]
    commits: Vec<serde_json::Value>,
    head_commit: Option<HeadCommit>,
    repository: Repository,
    sender: Option<User>,
    #[serde(skip)]
    delivery: String,
}

#[derive(Debug, Deserialize)]
struct HeadCommit {
    message: String,
}

#[derive(Debug, Deserialize)]
pub struct PullRequestHook {
    action: String,
    number: u64,
    pull_request: PullRequest,
    repository: Repository,
    sender: Option<User>,
}

#[derive(Debug, Deserialize)]
struct PullRequest {
    title: String,
    html_url: Option<String>,
    #[serde(default)]
    merged: bool,
    merged_at: Option<String>,
    merge_commit_sha: Option<String>,
    merged_by: Option<User>,
    base: Branch,
    head: Head,
}

#[derive(Debug, Deserialize)]
struct Branch {
    #[serde(rename = "ref")]
    name: String,
}

#[derive(Debug, Deserialize)]
struct Head {
    sha: String,
}

#[derive(Debug, Deserialize)]
pub struct WorkflowRunHook {
    action: String,
    workflow_run: WorkflowRun,
    repository: Repository,
}

#[derive(Debug, Deserialize)]
struct WorkflowRun {
    id: u64,
    name: Option<String>,
    run_number: u64,
    #[serde(default = "first_attempt")]
    run_attempt: u64,
    head_branch: Option<String>,
    head_sha: String,
    conclusion: Option<String>,
    html_url: Option<String>,
    updated_at: Option<String>,
    triggering_actor: Option<User>,
    actor: Option<User>,
}

fn first_attempt() -> u64 {
    1
}

#[derive(Debug, Deserialize)]
pub struct DeploymentStatusHook {
    deployment_status: DeploymentStatus,
    deployment: Deployment,
    repository: Repository,
}

#[derive(Debug, Deserialize)]
struct DeploymentStatus {
    state: String,
    target_url: Option<String>,
    created_at: Option<String>,
    creator: Option<User>,
}

#[derive(Debug, Deserialize)]
struct Deployment {
    id: u64,
    sha: String,
    environment: String,
    creator: Option<User>,
}

#[derive(Debug, Deserialize)]
struct User {
    login: String,
}

#[derive(Debug, Deserialize)]
struct Repository {
    id: u64,
    full_name: String,
    html_url: String,
}

impl Repository {
    /// The host GitHub serves from, which keeps IDs from github.com and a
    /// GitHub Enterprise Server apart.
    fn host(&self) -> String {
        let url = self.html_url.trim();
        let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
        rest.split('/').next().unwrap_or(rest).to_ascii_lowercase()
    }

    fn raw_ref(&self, path: &str) -> String {
        format!("github:{}/{}/{path}", self.host(), self.id)
    }
}

#[derive(Debug, Default)]
pub struct Github;

impl Collector for Github {
    type Record = Hook;
    const SOURCE: Source = Source::Github;

    fn collect(&mut self, hook: Hook, now: OffsetDateTime) -> Vec<IncomingChange> {
        match hook {
            Hook::Push(hook) => pushed(hook, now),
            Hook::PullRequest(hook) => merged(hook, now),
            Hook::WorkflowRun(hook) => finished_run(hook, now),
            Hook::DeploymentStatus(hook) => finished_deployment(hook, now),
            Hook::Other => None,
        }
        .into_iter()
        .collect()
    }
}

fn pushed(hook: PushHook, now: OffsetDateTime) -> Option<IncomingChange> {
    // A deleted branch or tag points at no commit.
    let sha =
        commit_sha(&hook.after).filter(|sha| !hook.deleted && sha.bytes().any(|b| b != b'0'))?;
    let (resource_type, name) = if let Some(tag) = hook.git_ref.strip_prefix("refs/tags/") {
        ("tag", tag)
    } else {
        (
            "branch",
            hook.git_ref
                .strip_prefix("refs/heads/")
                .unwrap_or(&hook.git_ref),
        )
    };
    let verb = if hook.forced {
        "Force-pushed"
    } else {
        "Pushed"
    };
    let summary = if resource_type == "tag" {
        format!("{verb} tag {name} at {}", &sha[..8])
    } else {
        let count = hook.commits.len();
        let commits = if count == 1 {
            "1 commit".to_owned()
        } else {
            format!("{count} commits")
        };
        let message = hook
            .head_commit
            .as_ref()
            .and_then(|commit| commit.message.lines().next())
            .map(|line| {
                format!(
                    ": {}",
                    line.chars().take(MAX_MESSAGE_CHARS).collect::<String>()
                )
            })
            .unwrap_or_default();
        format!("{verb} {commits} to {name}{message}")
    };
    Some(change(
        &hook.repository,
        hook.sender,
        Shape {
            resource_type,
            action: "push",
            occurred_at: now,
            summary,
            link: hook.compare,
            raw_ref: hook
                .repository
                // The ref is the pusher's text, so it stays out of the key;
                // the commit and delivery ID already name the push.
                .raw_ref(&format!("push/{sha}/{}", hook.delivery)),
            revisions: vec![sha],
            risk: PUSH_RISK,
        },
    ))
}

fn merged(hook: PullRequestHook, now: OffsetDateTime) -> Option<IncomingChange> {
    let pr = hook.pull_request;
    if hook.action != "closed" || !pr.merged {
        return None;
    }
    let mut revisions: Vec<String> = [pr.merge_commit_sha.as_deref(), Some(pr.head.sha.as_str())]
        .into_iter()
        .flatten()
        .filter_map(commit_sha)
        .collect();
    revisions.dedup();
    Some(change(
        &hook.repository,
        pr.merged_by.or(hook.sender),
        Shape {
            resource_type: "pull_request",
            action: "merge",
            occurred_at: time(pr.merged_at.as_deref()).unwrap_or(now),
            summary: format!(
                "Merged #{} into {}: {}",
                hook.number, pr.base.name, pr.title
            ),
            link: pr.html_url,
            raw_ref: hook
                .repository
                .raw_ref(&format!("pull/{}/merge", hook.number)),
            revisions,
            risk: MERGE_RISK,
        },
    ))
}

fn finished_run(hook: WorkflowRunHook, now: OffsetDateTime) -> Option<IncomingChange> {
    let run = hook.workflow_run;
    if hook.action != "completed" {
        return None;
    }
    let conclusion = run.conclusion.as_deref().unwrap_or("finished");
    let outcome = match conclusion {
        "success" => "succeeded",
        "failure" => "failed",
        "cancelled" => "was cancelled",
        "timed_out" => "timed out",
        // Skipped and neutral runs changed nothing.
        _ => return None,
    };
    let host = hook.repository.host();
    let name = run.name.as_deref().unwrap_or("Workflow");
    let on = run
        .head_branch
        .as_deref()
        .map(|branch| format!(" on {branch}"))
        .unwrap_or_default();
    let revisions = commit_sha(&run.head_sha)
        .into_iter()
        .chain([format!("github-run:{host}/{}", run.id)])
        .collect();
    Some(change(
        &hook.repository,
        run.triggering_actor.or(run.actor),
        Shape {
            resource_type: "workflow_run",
            action: conclusion,
            occurred_at: time(run.updated_at.as_deref()).unwrap_or(now),
            summary: format!("{name} #{}{on} {outcome}", run.run_number),
            link: run.html_url,
            raw_ref: hook
                .repository
                .raw_ref(&format!("run/{}/{}/{conclusion}", run.id, run.run_attempt)),
            revisions,
            risk: RUN_RISK,
        },
    ))
}

fn finished_deployment(hook: DeploymentStatusHook, now: OffsetDateTime) -> Option<IncomingChange> {
    let status = hook.deployment_status;
    let deployment = hook.deployment;
    let failed = match status.state.as_str() {
        "success" => false,
        "failure" | "error" => true,
        // Queued, pending and in-progress deployments aren't changes yet.
        _ => return None,
    };
    let sha = commit_sha(&deployment.sha);
    let commit = sha.as_deref().map_or("a commit", |sha| &sha[..8]);
    let summary = if failed {
        format!(
            "Deployment of {commit} to {} failed",
            deployment.environment
        )
    } else {
        format!("Deployed {commit} to {}", deployment.environment)
    };
    Some(change(
        &hook.repository,
        status.creator.or(deployment.creator),
        Shape {
            resource_type: "environment",
            action: "deploy",
            occurred_at: time(status.created_at.as_deref()).unwrap_or(now),
            summary,
            link: status.target_url,
            raw_ref: hook
                .repository
                .raw_ref(&format!("deployment/{}/{}", deployment.id, status.state)),
            revisions: sha.into_iter().collect(),
            risk: DEPLOYMENT_RISK,
        },
    ))
}

/// What differs between the hooks' changes.
struct Shape<'a> {
    resource_type: &'static str,
    action: &'a str,
    occurred_at: OffsetDateTime,
    summary: String,
    link: Option<String>,
    raw_ref: String,
    revisions: Vec<String>,
    risk: u8,
}

fn change(repository: &Repository, user: Option<User>, shape: Shape<'_>) -> IncomingChange {
    IncomingChange {
        occurred_at: shape.occurred_at,
        source: Github::SOURCE,
        kind: Kind::Deploy,
        action: shape.action.to_owned(),
        // GitHub names who triggered the event; without one, never guess.
        actor: user
            .map(|u| u.login)
            .filter(|login| !login.trim().is_empty())
            .unwrap_or_else(|| "unknown".to_owned()),
        target: Target {
            resource_type: Some(shape.resource_type.to_owned()),
            name: Some(repository.full_name.clone()),
            ..Target::default()
        },
        service: None,
        summary: shape.summary,
        diff: None,
        risk: Risk::try_from(shape.risk).expect("GitHub risks stay within 0 to 100"),
        links: shape.link.into_iter().collect(),
        raw_ref: shape.raw_ref,
        revisions: shape.revisions,
        found_late: false,
    }
}

/// A GitHub timestamp in UTC, within what RFC 3339 can write back.
fn time(text: Option<&str>) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text?.trim(), &Rfc3339)
        .ok()?
        .checked_to_offset(UtcOffset::UTC)
        .filter(|utc| (0..=9999).contains(&utc.year()))
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::{Value, json};
    use time::macros::datetime;

    use super::*;

    const NOW: OffsetDateTime = datetime!(2026-12-30 12:00 UTC);
    pub(crate) const SHA: &str = "279484c09fbe69ededfced8c1bb6e6d24616b468";

    fn repository() -> Value {
        json!({
            "id": 1_296_269,
            "full_name": "acme/payments",
            "html_url": "https://GitHub.com/acme/payments"
        })
    }

    /// Trimmed from GitHub's documented payloads.
    pub(crate) fn push_hook() -> Value {
        json!({
            "ref": "refs/heads/main",
            "before": "0d1a26e67d8f5eaf1f6ba5c57fc3c7d91ac0fd1c",
            "after": SHA,
            "created": false,
            "deleted": false,
            "forced": false,
            "compare": "https://github.com/acme/payments/compare/0d1a26e67d8f...279484c09fbe",
            "commits": [{"id": "e59094b8de0f2f91abbe4760a52d9137260252d8"}, {"id": SHA}],
            "head_commit": {"id": SHA, "message": "Raise checkout timeout\n\nIt was 2s."},
            "repository": repository(),
            "pusher": {"name": "ama"},
            "sender": {"login": "ama"}
        })
    }

    fn collect(event: &str, body: &Value) -> Vec<IncomingChange> {
        let hook = Hook::parse(event, "delivery-1", body.to_string().as_bytes()).unwrap();
        Github.collect(hook, NOW)
    }

    #[test]
    fn push_becomes_a_change_with_its_head_commit() {
        let [change] = collect("push", &push_hook()).try_into().unwrap();
        assert_eq!(change.source, Source::Github);
        assert_eq!(change.action, "push");
        assert_eq!(change.actor, "ama");
        assert_eq!(
            change.summary,
            "Pushed 2 commits to main: Raise checkout timeout"
        );
        assert_eq!(change.occurred_at, NOW);
        assert_eq!(change.target.name.as_deref(), Some("acme/payments"));
        assert_eq!(change.target.resource_type.as_deref(), Some("branch"));
        assert_eq!(
            change.raw_ref,
            format!("github:github.com/1296269/push/{SHA}/delivery-1")
        );
        assert_eq!(change.revisions, [SHA]);
        assert_eq!(change.links.len(), 1);
    }

    #[test]
    fn pushing_the_same_commit_again_is_a_new_push() {
        let body = push_hook().to_string();
        let raw_ref = |delivery| {
            let hook = Hook::parse("push", delivery, body.as_bytes()).unwrap();
            Github.collect(hook, NOW).pop().unwrap().raw_ref
        };
        assert_eq!(raw_ref("delivery-1"), raw_ref("delivery-1"));
        assert_ne!(raw_ref("delivery-1"), raw_ref("delivery-2"));
    }

    #[test]
    fn tags_and_force_pushes_say_so_and_deletions_are_ignored() {
        let mut tag = push_hook();
        tag["ref"] = json!("refs/tags/v1.43");
        tag["forced"] = json!(true);
        let [change] = collect("push", &tag).try_into().unwrap();
        assert_eq!(change.summary, "Force-pushed tag v1.43 at 279484c0");
        assert_eq!(change.target.resource_type.as_deref(), Some("tag"));

        let mut one = push_hook();
        one["commits"] = json!([{"id": SHA}]);
        let [change] = collect("push", &one).try_into().unwrap();
        assert_eq!(
            change.summary,
            "Pushed 1 commit to main: Raise checkout timeout"
        );

        let mut deleted = push_hook();
        deleted["deleted"] = json!(true);
        deleted["after"] = json!("0000000000000000000000000000000000000000");
        assert!(collect("push", &deleted).is_empty());
    }

    #[test]
    fn merged_pull_request_carries_both_commits() {
        let body = json!({
            "action": "closed",
            "number": 16,
            "pull_request": {
                "title": "Raise checkout timeout",
                "html_url": "https://github.com/acme/payments/pull/16",
                "merged": true,
                "merged_at": "2026-12-30T08:59:58Z",
                "merge_commit_sha": SHA,
                "merged_by": {"login": "kofi"},
                "base": {"ref": "main"},
                "head": {"sha": "e59094b8de0f2f91abbe4760a52d9137260252d8"}
            },
            "repository": repository(),
            "sender": {"login": "ama"}
        });
        let [change] = collect("pull_request", &body).try_into().unwrap();
        assert_eq!(change.actor, "kofi");
        assert_eq!(
            change.summary,
            "Merged #16 into main: Raise checkout timeout"
        );
        assert_eq!(change.occurred_at, datetime!(2026-12-30 08:59:58 UTC));
        assert_eq!(
            change.revisions,
            [SHA, "e59094b8de0f2f91abbe4760a52d9137260252d8"]
        );
        assert_eq!(change.raw_ref, "github:github.com/1296269/pull/16/merge");

        let mut closed = body.clone();
        closed["pull_request"]["merged"] = json!(false);
        assert!(collect("pull_request", &closed).is_empty());
        let mut opened = body;
        opened["action"] = json!("opened");
        assert!(collect("pull_request", &opened).is_empty());
    }

    fn run(conclusion: Option<&str>) -> Value {
        json!({
            "action": if conclusion.is_some() { "completed" } else { "in_progress" },
            "workflow_run": {
                "id": 30_433_642,
                "name": "Build",
                "run_number": 562,
                "run_attempt": 2,
                "head_branch": "main",
                "head_sha": SHA,
                "conclusion": conclusion,
                "html_url": "https://github.com/acme/payments/actions/runs/30433642",
                "updated_at": "2026-12-30T09:04:00Z",
                "actor": {"login": "ama"},
                "triggering_actor": {"login": "kofi"}
            },
            "repository": repository()
        })
    }

    #[test]
    fn finished_workflow_run_carries_its_commit_and_run() {
        let [change] = collect("workflow_run", &run(Some("failure")))
            .try_into()
            .unwrap();
        assert_eq!(change.summary, "Build #562 on main failed");
        assert_eq!(change.actor, "kofi");
        assert_eq!(change.action, "failure");
        assert_eq!(
            change.revisions,
            [SHA.to_owned(), "github-run:github.com/30433642".to_owned()]
        );
        assert_eq!(
            change.raw_ref,
            "github:github.com/1296269/run/30433642/2/failure"
        );
        assert!(collect("workflow_run", &run(None)).is_empty());
        assert!(collect("workflow_run", &run(Some("skipped"))).is_empty());
    }

    #[test]
    fn finished_deployment_names_commit_and_environment() {
        let body = |state: &str| {
            json!({
                "deployment_status": {
                    "state": state,
                    "target_url": "https://github.com/acme/payments/actions/runs/30433642",
                    "created_at": "2026-12-30T09:10:00Z",
                    "creator": {"login": "github-actions[bot]"}
                },
                "deployment": {"id": 145, "sha": SHA, "environment": "production"},
                "repository": repository()
            })
        };
        let [change] = collect("deployment_status", &body("success"))
            .try_into()
            .unwrap();
        assert_eq!(change.summary, "Deployed 279484c0 to production");
        assert_eq!(change.actor, "github-actions[bot]");
        assert_eq!(change.revisions, [SHA]);
        let [change] = collect("deployment_status", &body("failure"))
            .try_into()
            .unwrap();
        assert_eq!(
            change.summary,
            "Deployment of 279484c0 to production failed"
        );
        assert!(collect("deployment_status", &body("in_progress")).is_empty());
    }

    #[test]
    fn other_events_are_ignored_without_reading_them() {
        assert!(collect("ping", &json!({"zen": "Design for failure."})).is_empty());
        assert!(matches!(
            Hook::parse("issues", "", b"not json"),
            Ok(Hook::Other)
        ));
        assert!(Hook::parse("push", "delivery-1", b"{}").is_err());
        let body = push_hook().to_string();
        for delivery in ["", "a/b", &"a".repeat(65)] {
            assert!(
                Hook::parse("push", delivery, body.as_bytes()).is_err(),
                "{delivery:?}"
            );
        }
    }
}
