//! The GitLab collector: merges, finished pipelines and finished deployments
//! from GitLab's webhooks. Other hooks are ignored.
//!
//! Each change carries the commit SHAs and pipeline it belongs to, so a merge,
//! the pipeline it started and the rollout the agent sees join one change set.

use serde::Deserialize;
use tidemark_core::{Collector, IncomingChange, Kind, Risk, Source, Target, commit_sha};
use time::{
    OffsetDateTime, PrimitiveDateTime, UtcOffset, format_description::well_known::Rfc3339,
    macros::format_description,
};

/// A merge or pipeline is not a rollout by itself, so it ranks below one.
const MERGE_RISK: u8 = 20;
const PIPELINE_RISK: u8 = 20;
const DEPLOYMENT_RISK: u8 = 40;

/// A webhook body, told apart by `object_kind`.
#[derive(Debug, Deserialize)]
#[serde(tag = "object_kind", rename_all = "snake_case")]
pub enum Hook {
    MergeRequest(MergeRequestHook),
    Pipeline(PipelineHook),
    Deployment(DeploymentHook),
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
pub struct MergeRequestHook {
    user: Option<User>,
    project: Project,
    object_attributes: MergeRequest,
}

#[derive(Debug, Deserialize)]
struct MergeRequest {
    iid: u64,
    action: Option<String>,
    title: String,
    target_branch: String,
    url: Option<String>,
    merged_at: Option<String>,
    updated_at: Option<String>,
    merge_commit_sha: Option<String>,
    squash_commit_sha: Option<String>,
    last_commit: Option<Commit>,
}

#[derive(Debug, Deserialize)]
struct Commit {
    id: String,
}

#[derive(Debug, Deserialize)]
pub struct PipelineHook {
    user: Option<User>,
    project: Project,
    object_attributes: Pipeline,
}

#[derive(Debug, Deserialize)]
struct Pipeline {
    id: u64,
    #[serde(rename = "ref")]
    git_ref: Option<String>,
    sha: String,
    status: String,
    finished_at: Option<String>,
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DeploymentHook {
    user: Option<User>,
    project: Project,
    status: String,
    deployment_id: u64,
    environment: String,
    short_sha: Option<String>,
    /// The only place the payload gives the full commit SHA.
    commit_url: Option<String>,
    deployable_url: Option<String>,
    status_changed_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct User {
    username: String,
}

#[derive(Debug, Deserialize)]
struct Project {
    path_with_namespace: String,
    web_url: String,
}

impl Hook {
    /// Whether the hook's project page is the project its path names; true
    /// for hooks Tidemark ignores.
    pub fn url_matches_path(&self) -> bool {
        match self {
            Self::MergeRequest(hook) => hook.project.url_matches_path(),
            Self::Pipeline(hook) => hook.project.url_matches_path(),
            Self::Deployment(hook) => hook.project.url_matches_path(),
            Self::Other => true,
        }
    }
}

impl Project {
    /// The host and port GitLab serves from, which keeps pipeline IDs from
    /// two GitLab instances apart.
    fn host(&self) -> String {
        let url = self.web_url.trim();
        let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
        rest.split('/').next().unwrap_or(rest).to_ascii_lowercase()
    }

    /// The project's path, as teams and the senders file name it. Keys use it
    /// rather than the numeric ID, so a hook bound to some paths can only
    /// make keys under them.
    fn path(&self) -> String {
        self.path_with_namespace.trim().to_ascii_lowercase()
    }

    fn raw_ref(&self, rest: &str) -> String {
        format!("gitlab:{}/{}/{rest}", self.host(), self.path())
    }

    /// Whether `web_url` points at the project its path names, so a hook
    /// can't link a change to another project's page.
    /// Whether `link` is one of the project's pages: under its `web_url`,
    /// then `/-/`, over HTTP or HTTPS, with no dot segment or backslash that
    /// a browser would resolve to somewhere outside it.
    fn owns_link(&self, link: &str) -> bool {
        let base = self.web_url.trim().trim_end_matches('/');
        let path = link.split(['?', '#']).next().unwrap_or(link);
        // Browsers drop tabs and newlines from a URL, so `.\t.` is `..`.
        let wanders = link
            .chars()
            .any(|c| c.is_ascii_control() || c.is_whitespace())
            || path.contains('\\')
            || path.to_ascii_lowercase().contains("%2e")
            || path
                .split('/')
                .any(|segment| segment == "." || segment == "..");
        !wanders
            && (base.starts_with("https://") || base.starts_with("http://"))
            && link
                .get(..base.len() + 3)
                .is_some_and(|start| start.eq_ignore_ascii_case(&format!("{base}/-/")))
    }

    fn url_matches_path(&self) -> bool {
        let url = self.web_url.trim().trim_end_matches('/');
        let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
        rest.split_once('/')
            .is_some_and(|(_, path)| path.eq_ignore_ascii_case(self.path_with_namespace.trim()))
    }
}

/// `gitlab-pipeline:<host>/<project path>/<id>`. Pipeline IDs are unique per
/// GitLab instance, but the path keeps a pipeline from joining another
/// project's change set under a borrowed ID.
pub fn pipeline_ref(host: &str, path: &str, id: impl std::fmt::Display) -> String {
    format!(
        "gitlab-pipeline:{}/{}/{id}",
        host.to_ascii_lowercase(),
        path.trim_matches('/').to_ascii_lowercase()
    )
}

#[derive(Debug, Default)]
pub struct Gitlab;

impl Collector for Gitlab {
    type Record = Hook;
    const SOURCE: Source = Source::Gitlab;

    fn collect(&mut self, hook: Hook, now: OffsetDateTime) -> Vec<IncomingChange> {
        match hook {
            Hook::MergeRequest(hook) => merged(hook, now),
            Hook::Pipeline(hook) => finished_pipeline(hook, now),
            Hook::Deployment(hook) => finished_deployment(hook, now),
            Hook::Other => None,
        }
        .into_iter()
        .collect()
    }
}

fn merged(hook: MergeRequestHook, now: OffsetDateTime) -> Option<IncomingChange> {
    let mr = hook.object_attributes;
    if mr.action.as_deref() != Some("merge") {
        return None;
    }
    let revisions = [
        mr.merge_commit_sha.as_deref(),
        mr.squash_commit_sha.as_deref(),
        mr.last_commit.as_ref().map(|c| c.id.as_str()),
    ]
    .into_iter()
    .flatten()
    .filter_map(commit_sha)
    .collect();
    Some(change(
        &hook.project,
        hook.user,
        Shape {
            resource_type: "merge_request",
            action: "merge",
            occurred_at: time(mr.merged_at.as_deref().or(mr.updated_at.as_deref())).unwrap_or(now),
            summary: format!("Merged !{} into {}: {}", mr.iid, mr.target_branch, mr.title),
            link: mr.url,
            raw_ref: hook
                .project
                .raw_ref(&format!("merge_request/{}/merge", mr.iid)),
            revisions,
            risk: MERGE_RISK,
        },
    ))
}

fn finished_pipeline(hook: PipelineHook, now: OffsetDateTime) -> Option<IncomingChange> {
    let pipeline = hook.object_attributes;
    let outcome = outcome(&pipeline.status)?;
    let host = hook.project.host();
    let on = pipeline
        .git_ref
        .as_deref()
        .map(|r| format!(" on {r}"))
        .unwrap_or_default();
    let revisions = commit_sha(&pipeline.sha)
        .into_iter()
        .chain([pipeline_ref(&host, &hook.project.path(), pipeline.id)])
        .collect();
    let link = pipeline.url.or_else(|| {
        Some(format!(
            "{}/-/pipelines/{}",
            hook.project.web_url.trim_end_matches('/'),
            pipeline.id
        ))
    });
    Some(change(
        &hook.project,
        hook.user,
        Shape {
            resource_type: "pipeline",
            action: &pipeline.status,
            occurred_at: time(pipeline.finished_at.as_deref()).unwrap_or(now),
            summary: format!("Pipeline #{}{on} {outcome}", pipeline.id),
            link,
            raw_ref: hook
                .project
                .raw_ref(&format!("pipeline/{}/{}", pipeline.id, pipeline.status)),
            revisions,
            risk: PIPELINE_RISK,
        },
    ))
}

fn finished_deployment(hook: DeploymentHook, now: OffsetDateTime) -> Option<IncomingChange> {
    let outcome = outcome(&hook.status)?;
    let sha = hook
        .commit_url
        .as_deref()
        .and_then(|url| url.trim_end_matches('/').rsplit_once("/-/commit/"))
        .and_then(|(_, sha)| commit_sha(sha));
    let commit = hook
        .short_sha
        .clone()
        .or_else(|| sha.as_ref().map(|sha| sha[..8].to_owned()))
        .unwrap_or_else(|| "a commit".to_owned());
    let summary = if hook.status == "success" {
        format!("Deployed {commit} to {}", hook.environment)
    } else {
        format!("Deployment of {commit} to {} {outcome}", hook.environment)
    };
    Some(change(
        &hook.project,
        hook.user,
        Shape {
            resource_type: "environment",
            action: "deploy",
            occurred_at: time(hook.status_changed_at.as_deref()).unwrap_or(now),
            summary,
            link: hook.deployable_url.or(hook.commit_url),
            raw_ref: hook.project.raw_ref(&format!(
                "deployment/{}/{}",
                hook.deployment_id, hook.status
            )),
            revisions: sha.into_iter().collect(),
            risk: DEPLOYMENT_RISK,
        },
    ))
}

/// How a finished pipeline or deployment ended. Running and pending ones
/// aren't changes yet.
fn outcome(status: &str) -> Option<&'static str> {
    match status {
        "success" => Some("succeeded"),
        "failed" => Some("failed"),
        "canceled" => Some("was canceled"),
        _ => None,
    }
}

/// What differs between the three hooks' changes.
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

fn change(project: &Project, user: Option<User>, shape: Shape<'_>) -> IncomingChange {
    IncomingChange {
        occurred_at: shape.occurred_at,
        source: Gitlab::SOURCE,
        kind: Kind::Deploy,
        action: shape.action.to_owned(),
        // GitLab names who triggered the hook; without one, never guess.
        actor: user
            .map(|u| u.username)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "unknown".to_owned()),
        target: Target {
            resource_type: Some(shape.resource_type.to_owned()),
            name: Some(project.path_with_namespace.clone()),
            ..Target::default()
        },
        service: None,
        summary: shape.summary,
        diff: None,
        risk: Risk::try_from(shape.risk).expect("GitLab risks stay within 0 to 100"),
        // Only links to the project's own pages, which GitLab's always are, so
        // a hook can't put a link to somewhere else on a change.
        links: shape
            .link
            .filter(|link| project.owns_link(link))
            .into_iter()
            .collect(),
        raw_ref: shape.raw_ref,
        revisions: shape.revisions,
        found_late: false,
    }
}

/// A GitLab timestamp in UTC. GitLab 19.0 moved from `2016-08-12 15:23:28 UTC`
/// to RFC 3339; older instances still send the first form, or a numeric
/// offset such as `+0200`.
fn time(text: Option<&str>) -> Option<OffsetDateTime> {
    let text = text?.trim();
    let parsed = OffsetDateTime::parse(text, &Rfc3339)
        .ok()
        .or_else(|| {
            let utc = text.strip_suffix(" UTC")?;
            PrimitiveDateTime::parse(
                utc,
                format_description!("[year]-[month]-[day] [hour]:[minute]:[second]"),
            )
            .ok()
            .map(PrimitiveDateTime::assume_utc)
        })
        .or_else(|| {
            OffsetDateTime::parse(
                text,
                format_description!(
                    "[year]-[month]-[day] [hour]:[minute]:[second] [offset_hour sign:mandatory][offset_minute]"
                ),
            )
            .ok()
        })?;
    // Stored times must stay within what RFC 3339 can write back.
    parsed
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

    fn project() -> Value {
        json!({
            "id": 30,
            "name": "payments",
            "path_with_namespace": "shop/payments",
            "web_url": "https://GitLab.example.com:8443/shop/payments"
        })
    }

    /// Recorded from GitLab's documented payloads, trimmed to what matters.
    pub(crate) fn merge_hook() -> Value {
        json!({
            "object_kind": "merge_request",
            "event_type": "merge_request",
            "user": {"id": 1, "name": "Ama Owusu", "username": "ama"},
            "project": project(),
            "object_attributes": {
                "iid": 16,
                "action": "merge",
                "state": "merged",
                "title": "Raise checkout timeout",
                "target_branch": "main",
                "url": "https://gitlab.example.com:8443/shop/payments/-/merge_requests/16",
                "updated_at": "2026-12-30T09:00:00.000Z",
                "merged_at": "2026-12-30T08:59:58.000Z",
                "merge_commit_sha": SHA,
                "squash_commit_sha": null,
                "last_commit": {"id": "e59094b8de0f2f91abbe4760a52d9137260252d8"}
            }
        })
    }

    pub(crate) fn pipeline_hook(status: &str) -> Value {
        json!({
            "object_kind": "pipeline",
            "user": {"id": 1, "name": "Ama Owusu", "username": "ama"},
            "project": project(),
            "object_attributes": {
                "id": 9113,
                "iid": 3,
                "ref": "main",
                "sha": SHA,
                "status": status,
                "created_at": "2016-08-12 15:23:28 UTC",
                "finished_at": "2016-08-12 15:26:29 UTC"
            }
        })
    }

    fn deployment_hook(status: &str) -> Value {
        json!({
            "object_kind": "deployment",
            "status": status,
            "status_changed_at": "2021-04-28 21:50:00 +0200",
            "deployment_id": 15,
            "deployable_id": 796,
            "deployable_url": "https://gitlab.example.com:8443/shop/payments/-/jobs/796",
            "environment": "production",
            "project": project(),
            "short_sha": "279484c0",
            "user": {"id": 1, "name": "Kofi Mensah", "username": "kofi"},
            "commit_url": format!("https://gitlab.example.com:8443/shop/payments/-/commit/{SHA}"),
            "commit_title": "Raise checkout timeout"
        })
    }

    fn collect(body: Value) -> Vec<IncomingChange> {
        let hook: Hook = serde_json::from_value(body).unwrap();
        Gitlab.collect(hook, NOW)
    }

    #[test]
    fn links_only_to_the_projects_own_pages() {
        let [change] = collect(merge_hook()).try_into().unwrap();
        assert_eq!(
            change.links,
            ["https://gitlab.example.com:8443/shop/payments/-/merge_requests/16"]
        );
        for elsewhere in [
            "https://phish.example.com/shop/payments/-/merge_requests/16",
            "https://gitlab.example.com:8443/search/api/-/merge_requests/16",
            "https://gitlab.example.com:8443/shop/payments-evil/-/merge_requests/16",
            "https://gitlab.example.com:8443/shop/payments/-/../../../search/api/-/jobs/1",
            "https://gitlab.example.com:8443/shop/payments/-/%2e%2e/%2E%2E/search/api",
            "https://gitlab.example.com:8443/shop/payments/-/..\\..\\search",
            "https://gitlab.example.com:8443/shop/payments/-/.\t./.\n./search/api",
            "https://gitlab.example.com:8443/shop/payments/-/%\t2e%2\re/search/api",
            "https://gitlab.example.com:8443/shop/payments/-/a b",
            "javascript:alert(1)",
        ] {
            let mut hook = merge_hook();
            hook["object_attributes"]["url"] = json!(elsewhere);
            let [change] = collect(hook).try_into().unwrap();
            assert!(change.links.is_empty(), "{elsewhere}");
        }
    }

    #[test]
    fn merge_becomes_a_change_with_its_commits() {
        let [change] = collect(merge_hook()).try_into().unwrap();
        assert_eq!(change.source, Source::Gitlab);
        assert_eq!(change.action, "merge");
        assert_eq!(change.actor, "ama");
        assert_eq!(
            change.summary,
            "Merged !16 into main: Raise checkout timeout"
        );
        assert_eq!(change.occurred_at, datetime!(2026-12-30 08:59:58 UTC));
        assert_eq!(change.target.name.as_deref(), Some("shop/payments"));
        assert_eq!(
            change.target.resource_type.as_deref(),
            Some("merge_request")
        );
        assert_eq!(
            change.raw_ref,
            "gitlab:gitlab.example.com:8443/shop/payments/merge_request/16/merge"
        );
        assert_eq!(
            change.revisions,
            [SHA, "e59094b8de0f2f91abbe4760a52d9137260252d8"]
        );
        assert_eq!(
            change.links,
            ["https://gitlab.example.com:8443/shop/payments/-/merge_requests/16"]
        );
    }

    #[test]
    fn other_merge_request_actions_are_ignored() {
        let mut hook = merge_hook();
        hook["object_attributes"]["action"] = json!("update");
        assert!(collect(hook).is_empty());
    }

    #[test]
    fn finished_pipeline_carries_its_commit_and_id() {
        let [change] = collect(pipeline_hook("failed")).try_into().unwrap();
        assert_eq!(change.summary, "Pipeline #9113 on main failed");
        assert_eq!(change.action, "failed");
        assert_eq!(change.occurred_at, datetime!(2016-08-12 15:26:29 UTC));
        assert_eq!(
            change.revisions,
            [
                SHA,
                "gitlab-pipeline:gitlab.example.com:8443/shop/payments/9113"
            ]
        );
        assert_eq!(
            change.links,
            ["https://GitLab.example.com:8443/shop/payments/-/pipelines/9113"]
        );
        assert_eq!(
            change.raw_ref,
            "gitlab:gitlab.example.com:8443/shop/payments/pipeline/9113/failed"
        );
    }

    #[test]
    fn running_pipelines_and_deployments_are_not_changes_yet() {
        for status in ["running", "pending", "created"] {
            assert!(collect(pipeline_hook(status)).is_empty(), "{status}");
            assert!(collect(deployment_hook(status)).is_empty(), "{status}");
        }
    }

    #[test]
    fn deployment_takes_its_commit_from_the_commit_url() {
        let [change] = collect(deployment_hook("success")).try_into().unwrap();
        assert_eq!(change.summary, "Deployed 279484c0 to production");
        assert_eq!(change.actor, "kofi");
        assert_eq!(change.revisions, [SHA]);
        assert_eq!(change.occurred_at, datetime!(2021-04-28 19:50:00 UTC));
        assert_eq!(change.risk.get(), DEPLOYMENT_RISK);

        let [failed] = collect(deployment_hook("canceled")).try_into().unwrap();
        assert_eq!(
            failed.summary,
            "Deployment of 279484c0 to production was canceled"
        );
    }

    #[test]
    fn missing_user_is_unknown() {
        let mut hook = pipeline_hook("success");
        hook.as_object_mut().unwrap().remove("user");
        let [change] = collect(hook).try_into().unwrap();
        assert_eq!(change.actor, "unknown");
    }

    #[test]
    fn other_hooks_are_ignored() {
        let push = json!({"object_kind": "push", "ref": "refs/heads/main"});
        assert!(collect(push).is_empty());
    }

    #[test]
    fn reads_every_gitlab_time_format() {
        let want = datetime!(2026-12-30 09:00 UTC);
        for text in [
            "2026-12-30T09:00:00.000Z",
            "2026-12-30T11:00:00.000+02:00",
            "2026-12-30 09:00:00 UTC",
            "2026-12-30 10:00:00 +0100",
        ] {
            assert_eq!(time(Some(text)), Some(want), "{text}");
        }
        assert_eq!(time(Some("yesterday")), None);
        assert_eq!(time(None), None);
    }

    #[test]
    fn unreadable_time_falls_back_to_arrival() {
        let mut hook = pipeline_hook("success");
        hook["object_attributes"]["finished_at"] = json!("soon");
        let [change] = collect(hook).try_into().unwrap();
        assert_eq!(change.occurred_at, NOW);
    }
}
