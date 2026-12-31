//! Asks the API server, at startup, whether this agent can do more than it
//! needs: write to the types it watches, or read Secrets, across the cluster
//! or in any one namespace. The agent never uses such permissions, but a
//! stolen token could.

use std::fmt;

use k8s_openapi::api::{
    authorization::v1::{
        ResourceAttributes, ResourceRule, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec,
        SelfSubjectRulesReview, SelfSubjectRulesReviewSpec,
    },
    core::v1::Namespace,
};
use kube::{
    Api,
    api::{ListParams, PostParams},
};

/// Most entries a heartbeat carries, as the server allows.
const MAX_REPORTED: usize = 64;

/// The types the agent watches, as API group and resource.
const WATCHED: [(&str, &str); 8] = [
    ("apps", "deployments"),
    ("apps", "statefulsets"),
    ("apps", "daemonsets"),
    ("", "services"),
    ("", "configmaps"),
    ("", "nodes"),
    ("autoscaling", "horizontalpodautoscalers"),
    ("argoproj.io", "applications"),
];

const WRITES: [&str; 5] = ["create", "update", "patch", "delete", "deletecollection"];

const READS: [&str; 3] = ["get", "list", "watch"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Permission {
    verb: &'static str,
    group: &'static str,
    resource: &'static str,
}

/// As `kubectl auth can-i` takes it, such as `patch deployments.apps`.
impl fmt::Display for Permission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.verb, self.resource)?;
        if !self.group.is_empty() {
            write!(f, ".{}", self.group)?;
        }
        Ok(())
    }
}

/// Every permission the agent must not have: each write on each watched
/// type, then each read on Secrets.
fn unwanted() -> impl Iterator<Item = Permission> {
    let writes = WATCHED.into_iter().flat_map(|(group, resource)| {
        WRITES.into_iter().map(move |verb| Permission {
            verb,
            group,
            resource,
        })
    });
    let secrets = READS.into_iter().map(|verb| Permission {
        verb,
        group: "",
        resource: "secrets",
    });
    writes.chain(secrets)
}

/// Logs a warning when this agent has unwanted permissions, and returns
/// them for its heartbeats; `None` when the API server didn't answer.
/// Secrets in `helm_namespaces` are read on purpose and not reported.
pub async fn check(client: &kube::Client, helm_namespaces: &[String]) -> Option<Vec<String>> {
    let mut extra = match extra(client).await {
        Ok(extra) => extra,
        Err(error) => {
            tracing::warn!(%error, "could not check this agent's permissions");
            return None;
        }
    };
    // Granted across the cluster, it is granted in every namespace too.
    if !extra.iter().any(|p| p.ends_with(" secrets")) {
        match secret_namespaces(client, helm_namespaces).await {
            Ok(namespaces) => {
                extra.extend(namespaces.iter().map(|ns| format!("read secrets in {ns}")));
            }
            Err(error) => tracing::warn!(
                %error,
                "could not check this agent's Secret access namespace by namespace; \
                 its ClusterRole needs list on namespaces"
            ),
        }
    }
    if !extra.is_empty() {
        tracing::warn!(
            permissions = ?extra,
            "this agent can do more than read what it watches; \
             remove these permissions from its service account"
        );
    }
    Some(at_most_reported(extra))
}

/// `extra` cut to what a heartbeat carries, the last entry saying how many
/// more there were.
fn at_most_reported(mut extra: Vec<String>) -> Vec<String> {
    if extra.len() > MAX_REPORTED {
        let more = extra.len() - (MAX_REPORTED - 1);
        extra.truncate(MAX_REPORTED - 1);
        extra.push(format!("and {more} more"));
    }
    extra
}

/// Whether `rule` lets its holder read Secrets, by name or all of them.
fn reads_secrets(rule: &ResourceRule) -> bool {
    let any = |values: Option<&Vec<String>>, wanted: &[&str]| {
        values.is_some_and(|values| {
            values
                .iter()
                .any(|value| value == "*" || wanted.contains(&value.as_str()))
        })
    };
    any(rule.api_groups.as_ref(), &[""])
        && any(rule.resources.as_ref(), &["secrets"])
        && any(Some(&rule.verbs), &READS)
}

/// The namespaces, besides `skip`, where a Role lets this agent read
/// Secrets. Asks for each namespace's rules, and where the API server says
/// its answer is incomplete, as a webhook authorizer can make it, asks
/// about each read instead.
async fn secret_namespaces(client: &kube::Client, skip: &[String]) -> kube::Result<Vec<String>> {
    let namespaces: Api<Namespace> = Api::all(client.clone());
    let rules: Api<SelfSubjectRulesReview> = Api::all(client.clone());
    let mut found = Vec::new();
    for namespace in namespaces.list_metadata(&ListParams::default()).await? {
        let Some(name) = namespace.metadata.name else {
            continue;
        };
        if skip.iter().any(|s| s.trim() == name) {
            continue;
        }
        let review = SelfSubjectRulesReview {
            spec: SelfSubjectRulesReviewSpec {
                namespace: Some(name.clone()),
            },
            ..SelfSubjectRulesReview::default()
        };
        let status = rules.create(&PostParams::default(), &review).await?.status;
        let reads = match status {
            Some(status) if status.resource_rules.iter().any(reads_secrets) => true,
            Some(status) if !status.incomplete => false,
            _ => can_read_secrets_in(client, &name).await?,
        };
        if reads {
            found.push(name);
        }
    }
    Ok(found)
}

/// Whether this agent may get, list or watch Secrets in `namespace`.
async fn can_read_secrets_in(client: &kube::Client, namespace: &str) -> kube::Result<bool> {
    let reviews: Api<SelfSubjectAccessReview> = Api::all(client.clone());
    for verb in READS {
        let review = SelfSubjectAccessReview {
            spec: SelfSubjectAccessReviewSpec {
                resource_attributes: Some(ResourceAttributes {
                    verb: Some(verb.into()),
                    resource: Some("secrets".into()),
                    namespace: Some(namespace.into()),
                    ..ResourceAttributes::default()
                }),
                ..SelfSubjectAccessReviewSpec::default()
            },
            ..SelfSubjectAccessReview::default()
        };
        let answer = reviews.create(&PostParams::default(), &review).await?;
        if answer.status.is_some_and(|status| status.allowed) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The unwanted permissions this agent has across all namespaces.
async fn extra(client: &kube::Client) -> kube::Result<Vec<String>> {
    let reviews: Api<SelfSubjectAccessReview> = Api::all(client.clone());
    let mut extra = Vec::new();
    for permission in unwanted() {
        let review = SelfSubjectAccessReview {
            spec: SelfSubjectAccessReviewSpec {
                resource_attributes: Some(ResourceAttributes {
                    verb: Some(permission.verb.into()),
                    group: Some(permission.group.into()),
                    resource: Some(permission.resource.into()),
                    ..ResourceAttributes::default()
                }),
                ..SelfSubjectAccessReviewSpec::default()
            },
            ..SelfSubjectAccessReview::default()
        };
        let answer = reviews.create(&PostParams::default(), &review).await?;
        if answer.status.is_some_and(|status| status.allowed) {
            extra.push(permission.to_string());
        }
    }
    Ok(extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(groups: &[&str], resources: &[&str], verbs: &[&str]) -> ResourceRule {
        let owned = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        ResourceRule {
            api_groups: Some(owned(groups)),
            resources: Some(owned(resources)),
            verbs: owned(verbs),
            resource_names: None,
        }
    }

    #[test]
    fn secret_reads_are_found_through_wildcards_only_in_the_core_group() {
        assert!(reads_secrets(&rule(&[""], &["secrets"], &["get"])));
        assert!(reads_secrets(&rule(&["*"], &["*"], &["*"])));
        assert!(reads_secrets(&rule(
            &["", "apps"],
            &["pods", "secrets"],
            &["watch"]
        )));
        assert!(!reads_secrets(&rule(
            &[""],
            &["secrets"],
            &["create", "delete"]
        )));
        assert!(!reads_secrets(&rule(&[""], &["configmaps"], &["get"])));
        assert!(!reads_secrets(&rule(
            &["example.com"],
            &["secrets"],
            &["get"]
        )));
    }

    #[test]
    fn many_findings_are_cut_to_what_a_heartbeat_carries() {
        let few: Vec<String> = (0..3).map(|n| format!("read secrets in ns{n}")).collect();
        assert_eq!(at_most_reported(few.clone()), few);
        let many: Vec<String> = (0..100).map(|n| format!("read secrets in ns{n}")).collect();
        let cut = at_most_reported(many);
        assert_eq!(cut.len(), MAX_REPORTED);
        assert_eq!(cut[62], "read secrets in ns62");
        assert_eq!(cut[63], "and 37 more");
    }

    #[test]
    fn asks_about_writes_on_watched_types_and_secret_reads() {
        let asked: Vec<String> = unwanted().map(|p| p.to_string()).collect();
        assert_eq!(asked.len(), 8 * 5 + 3);
        for expected in [
            "create deployments.apps",
            "deletecollection horizontalpodautoscalers.autoscaling",
            "patch configmaps",
            "update nodes",
            "get secrets",
            "list secrets",
            "watch secrets",
        ] {
            assert!(asked.iter().any(|a| a == expected), "{expected}: {asked:?}");
        }
        assert!(!asked.iter().any(|a| a.starts_with("get deployments")));
    }
}
