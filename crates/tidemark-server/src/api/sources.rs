//! `GET /v1/sources`: each cluster, AWS account and webhook source, and each
//! deploy tool that has sent changes, with whether its changes name who made
//! them, when Tidemark last heard of one, and how long they are kept.

use std::collections::{BTreeMap, BTreeSet};

use axum::{Extension, Json, Router, extract::State, middleware, routing::get};
use serde::Serialize;
use tidemark_core::Source;
use time::OffsetDateTime;

use super::ApiError;
use crate::{
    app::AppState,
    auth::{self, Reader},
    store::{Agent, GAP_AFTER, SourceActivity},
};

pub fn routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/v1/sources", get(list))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_reader,
        ))
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct SourceRow {
    source: Source,
    /// The cluster or AWS account. `None` for GitLab, and for CloudTrail
    /// before its first event.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// Whether changes name who made them; `None` when the agent didn't say.
    names_who: Option<bool>,
    /// Where the actor comes from, or why there is none, in words.
    how: &'static str,
    #[serde(with = "time::serde::rfc3339::option")]
    last_event: Option<OffsetDateTime>,
    /// A Kubernetes agent's last heartbeat.
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    last_heard: Option<OffsetDateTime>,
    /// True when a Kubernetes agent has missed its heartbeats. A cluster
    /// with no agent on record isn't offline: nothing is known about it.
    offline: bool,
    /// What a Kubernetes agent may do beyond reading what it watches, such
    /// as `patch deployments.apps`. `None` when it didn't say.
    #[serde(skip_serializing_if = "Option::is_none")]
    extra_permissions: Option<Vec<String>>,
    retention_days: u16,
}

#[derive(Debug, Serialize)]
struct SourceList {
    sources: Vec<SourceRow>,
}

async fn list(
    State(state): State<AppState>,
    Extension(reader): Extension<Reader>,
) -> Result<Json<SourceList>, ApiError> {
    let scope = reader.scope();
    let activity = state.store.source_activity(scope).await?;
    let agents: Vec<Agent> = state
        .store
        .agents()
        .await?
        .into_iter()
        .filter(|agent| scope.sees_cluster(&agent.cluster))
        .collect();
    let configured = Configured {
        cloudtrail: state.cloudtrail && scope.may_see(Source::Cloudtrail),
        gitlab: (state.gitlab_secret.is_some()
            || state.senders.as_ref().is_some_and(|s| s.has_gitlab()))
            && scope.may_see(Source::Gitlab),
        github: state.github_secret.is_some() && scope.may_see(Source::Github),
    };
    let mut sources = rows(&activity, &agents, configured, OffsetDateTime::now_utc());
    for row in &mut sources {
        row.retention_days = state.retention.days(row.source);
        if let (Some(cluster), Some(extra)) = (&row.name, &mut row.extra_permissions) {
            // Such as `read secrets in ledger`: a namespace outside the
            // reader's teams isn't named to them.
            extra.retain(|entry| {
                entry
                    .rsplit_once(" in ")
                    .is_none_or(|(_, namespace)| scope.sees_namespace(cluster, namespace))
            });
        }
    }
    Ok(Json(SourceList { sources }))
}

/// Sources that are set up, so they get a row before their first event.
#[derive(Debug, Clone, Copy, Default)]
struct Configured {
    cloudtrail: bool,
    gitlab: bool,
    github: bool,
}

fn rows(
    activity: &[SourceActivity],
    agents: &[Agent],
    configured: Configured,
    now: OffsetDateTime,
) -> Vec<SourceRow> {
    let newest = |keep: &dyn Fn(&SourceActivity) -> bool| {
        activity
            .iter()
            .filter(|a| keep(a))
            .map(|a| a.last_event)
            .max()
    };
    let mut rows = Vec::new();

    let clusters: BTreeSet<&str> = agents
        .iter()
        .map(|agent| agent.cluster.as_str())
        .chain(
            activity
                .iter()
                .filter(|a| a.source == Source::Kubernetes)
                .filter_map(|a| a.cluster.as_deref()),
        )
        .collect();
    for cluster in clusters {
        let agent = agents.iter().find(|agent| agent.cluster == cluster);
        let (names_who, how) = match agent.and_then(|agent| agent.report.audit.as_deref()) {
            None => (None, "The agent hasn't said whether it reads the audit log"),
            Some([]) => (Some(false), "No audit log reader, so actors are unknown"),
            Some(readers) if readers.iter().any(|r| r == "cloudwatch") => {
                (Some(true), "Audit log from CloudWatch Logs")
            }
            Some(_) => (Some(true), "Audit log webhook"),
        };
        rows.push(SourceRow {
            source: Source::Kubernetes,
            name: Some(cluster.to_owned()),
            names_who,
            how,
            last_event: newest(&|a| {
                a.source == Source::Kubernetes && a.cluster.as_deref() == Some(cluster)
            }),
            last_heard: agent.map(|agent| agent.last_seen),
            offline: agent.is_some_and(|agent| now - agent.last_seen > GAP_AFTER),
            extra_permissions: agent.and_then(|agent| agent.report.extra_permissions.clone()),
            retention_days: 0,
        });
    }

    let accounts: BTreeMap<&str, OffsetDateTime> = activity
        .iter()
        .filter(|a| a.source == Source::Cloudtrail)
        .filter_map(|a| Some((a.aws_account.as_deref()?, a.last_event)))
        .fold(BTreeMap::new(), |mut accounts, (account, at)| {
            let newest = accounts.entry(account).or_insert(at);
            *newest = (*newest).max(at);
            accounts
        });
    let cloudtrail = |name: Option<&str>, last_event| SourceRow {
        source: Source::Cloudtrail,
        name: name.map(str::to_owned),
        names_who: Some(true),
        how: "The caller's ARN from CloudTrail",
        last_event,
        last_heard: None,
        offline: false,
        extra_permissions: None,
        retention_days: 0,
    };
    if accounts.is_empty() && configured.cloudtrail {
        rows.push(cloudtrail(None, None));
    }
    for (account, last_event) in accounts {
        rows.push(cloudtrail(Some(account), Some(last_event)));
    }

    let webhooks = [
        (
            Source::Gitlab,
            configured.gitlab,
            "The GitLab user in each webhook",
        ),
        (
            Source::Github,
            configured.github,
            "The GitHub user in each webhook",
        ),
    ];
    for (source, set_up, how) in webhooks {
        let last_event = newest(&|a| a.source == source);
        if last_event.is_none() && !set_up {
            continue;
        }
        rows.push(SourceRow {
            source,
            name: None,
            names_who: Some(true),
            how,
            last_event,
            last_heard: None,
            offline: false,
            extra_permissions: None,
            retention_days: 0,
        });
    }
    rows.extend(deploy_tool_rows(activity));
    rows
}

/// Sources that only show up once they send something: Terraform from CI,
/// and Argo CD, Flux and Helm from each cluster's agent.
fn deploy_tool_rows(activity: &[SourceActivity]) -> Vec<SourceRow> {
    let newest = |keep: &dyn Fn(&SourceActivity) -> bool| {
        activity
            .iter()
            .filter(|a| keep(a))
            .map(|a| a.last_event)
            .max()
    };
    let mut rows = Vec::new();
    let terraform = newest(&|a| a.source == Source::Terraform);
    if terraform.is_some() {
        rows.push(SourceRow {
            source: Source::Terraform,
            name: None,
            names_who: None,
            how: "The user CI names with each apply, or unknown if it names none",
            last_event: terraform,
            last_heard: None,
            offline: false,
            extra_permissions: None,
            retention_days: 0,
        });
    }
    let from_agents = [
        (
            Source::Argocd,
            None,
            "Who Argo CD says started the sync, argocd when automated, or unknown",
        ),
        (
            Source::Flux,
            Some(false),
            "Always flux, because Flux applies every revision itself",
        ),
        (
            Source::Helm,
            Some(false),
            "A Helm release records no one, so actors are unknown",
        ),
    ];
    for (source, names_who, how) in from_agents {
        let clusters: BTreeSet<&str> = activity
            .iter()
            .filter(|a| a.source == source)
            .filter_map(|a| a.cluster.as_deref())
            .collect();
        for cluster in clusters {
            rows.push(SourceRow {
                source,
                name: Some(cluster.to_owned()),
                names_who,
                how,
                last_event: newest(&|a| {
                    a.source == source && a.cluster.as_deref() == Some(cluster)
                }),
                last_heard: None,
                offline: false,
                extra_permissions: None,
                retention_days: 0,
            });
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;
    use crate::store::AgentReport;

    const NOW: OffsetDateTime = datetime!(2026-12-30 12:00 UTC);

    fn seen(
        source: Source,
        cluster: Option<&str>,
        account: Option<&str>,
        at: OffsetDateTime,
    ) -> SourceActivity {
        SourceActivity {
            source,
            cluster: cluster.map(Into::into),
            aws_account: account.map(Into::into),
            last_event: at,
        }
    }

    fn agent(cluster: &str, last_seen: OffsetDateTime, audit: Option<&[&str]>) -> Agent {
        Agent {
            cluster: cluster.into(),
            last_seen,
            report: AgentReport {
                audit: audit.map(|readers| readers.iter().map(|&r| r.to_owned()).collect()),
                extra_permissions: None,
            },
        }
    }

    #[test]
    fn clusters_say_whether_they_name_who_and_when_their_agent_went_quiet() {
        let activity = [
            seen(
                Source::Kubernetes,
                Some("prod"),
                None,
                datetime!(2026-12-30 11:58 UTC),
            ),
            seen(
                Source::Kubernetes,
                Some("prod"),
                None,
                datetime!(2026-12-30 11:00 UTC),
            ),
            seen(
                Source::Kubernetes,
                Some("legacy"),
                None,
                datetime!(2026-12-01 00:00 UTC),
            ),
        ];
        let agents = [
            agent(
                "prod",
                datetime!(2026-12-30 11:59:40 UTC),
                Some(&["cloudwatch"]),
            ),
            agent("staging", datetime!(2026-12-30 11:00 UTC), Some(&[])),
            agent("dev", datetime!(2026-12-30 11:59 UTC), None),
        ];
        let listed = rows(&activity, &agents, Configured::default(), NOW);
        let summary: Vec<_> = listed
            .iter()
            .map(|r| {
                (
                    r.name.as_deref().unwrap(),
                    r.names_who,
                    r.offline,
                    r.last_event,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("dev", None, false, None),
                ("legacy", None, false, Some(datetime!(2026-12-01 00:00 UTC))),
                (
                    "prod",
                    Some(true),
                    false,
                    Some(datetime!(2026-12-30 11:58 UTC))
                ),
                ("staging", Some(false), true, None),
            ]
        );
        assert_eq!(listed[2].how, "Audit log from CloudWatch Logs");
        assert_eq!(listed[3].how, "No audit log reader, so actors are unknown");
    }

    #[test]
    fn terraform_and_sync_tools_get_rows_once_they_send_something() {
        let at = datetime!(2026-12-30 11:00 UTC);
        let activity = [
            seen(Source::Terraform, None, Some("111122223333"), at),
            seen(Source::Argocd, Some("prod"), None, at),
            seen(Source::Flux, Some("prod"), None, at),
            seen(Source::Helm, Some("prod"), None, at),
            seen(Source::Helm, Some("staging"), None, at),
        ];
        let listed = rows(&activity, &[], Configured::default(), NOW);
        let summary: Vec<_> = listed
            .iter()
            .map(|r| (r.source, r.name.as_deref(), r.names_who))
            .collect();
        assert_eq!(
            summary,
            [
                (Source::Terraform, None, None),
                (Source::Argocd, Some("prod"), None),
                (Source::Flux, Some("prod"), Some(false)),
                (Source::Helm, Some("prod"), Some(false)),
                (Source::Helm, Some("staging"), Some(false)),
            ]
        );
        assert!(listed.iter().all(|r| r.last_event == Some(at)));
        assert!(rows(&[], &[], Configured::default(), NOW).is_empty());
    }

    #[test]
    fn accounts_and_gitlab_get_rows_from_events_or_setup() {
        let activity = [
            seen(
                Source::Cloudtrail,
                None,
                Some("111122223333"),
                datetime!(2026-12-30 10:00 UTC),
            ),
            seen(
                Source::Cloudtrail,
                None,
                Some("111122223333"),
                datetime!(2026-12-30 11:00 UTC),
            ),
            seen(
                Source::Cloudtrail,
                None,
                Some("444455556666"),
                datetime!(2026-12-29 10:00 UTC),
            ),
        ];
        let listed = rows(&activity, &[], Configured::default(), NOW);
        let names: Vec<_> = listed
            .iter()
            .map(|r| (r.name.as_deref(), r.last_event))
            .collect();
        assert_eq!(
            names,
            [
                (Some("111122223333"), Some(datetime!(2026-12-30 11:00 UTC))),
                (Some("444455556666"), Some(datetime!(2026-12-29 10:00 UTC))),
            ]
        );

        let set_up = Configured {
            cloudtrail: true,
            gitlab: true,
            github: true,
        };
        let listed = rows(&[], &[], set_up, NOW);
        let empty: Vec<_> = listed
            .iter()
            .map(|r| (r.source, r.name.as_deref(), r.last_event))
            .collect();
        assert_eq!(
            empty,
            [
                (Source::Cloudtrail, None, None),
                (Source::Gitlab, None, None),
                (Source::Github, None, None)
            ]
        );
    }

    #[tokio::test]
    async fn heartbeats_say_who_is_named_and_rows_follow_the_readers_teams() {
        use std::sync::Arc;

        use axum::{
            body::Body,
            http::{Request, StatusCode, header},
        };
        use serde_json::json;

        use crate::{
            api::testing::send,
            auth::tests::{offline, session_cookie},
            store::tests::memory_store,
            teams::Teams,
        };

        let mut state = AppState::new(memory_store().await, Some("dev".into()));
        let teams: Teams = serde_norway::from_str(
            "teams:\n  - {name: payments, groups: [payments-eng], clusters: {prod: [payments]}}\n",
        )
        .unwrap();
        state.oidc = Some(Arc::new(offline(teams, "https://tm.example.com/")));
        let extra = json!([
            "patch deployments.apps",
            "get secrets",
            "read secrets in payments",
            "write deployments in ledger",
            "could not check every namespace"
        ]);
        for (cluster, audit) in [("prod", json!(["webhook"])), ("staging", json!([]))] {
            let beat = Request::post("/v1/heartbeat")
                .header(header::AUTHORIZATION, "Bearer dev")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"cluster": cluster, "audit": audit, "extra_permissions": extra})
                        .to_string(),
                ))
                .unwrap();
            assert_eq!(send(state.clone(), beat).await.0, StatusCode::OK);
        }

        let cookie = session_cookie(&state, "ana@example.com", &["payments-eng"]).await;
        let request = Request::get("/v1/sources")
            .header(header::COOKIE, cookie)
            .body(Body::empty())
            .unwrap();
        let (status, body) = send(state, request).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let sources = body["sources"].as_array().unwrap();
        assert_eq!(sources.len(), 1, "staging is outside the team: {body}");
        assert_eq!(sources[0]["name"], "prod");
        assert_eq!(sources[0]["names_who"], true);
        assert_eq!(sources[0]["how"], "Audit log webhook");
        assert_eq!(sources[0]["offline"], false);
        assert_eq!(
            sources[0]["extra_permissions"],
            json!([
                "patch deployments.apps",
                "get secrets",
                "read secrets in payments",
                "could not check every namespace"
            ]),
            "ledger is outside the team"
        );
        assert_eq!(sources[0]["retention_days"], 90);
    }
}
