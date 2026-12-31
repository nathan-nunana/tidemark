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
    // What is granted across the cluster is granted in every namespace too,
    // so a namespace adds only what the cluster-wide answer lacks.
    let cluster_wide: Vec<String> = extra.iter().filter_map(|p| resource_of(p)).collect();
    let (in_namespaces, complete) = namespace_findings(client, helm_namespaces).await;
    extra.extend(
        in_namespaces
            .into_iter()
            .filter(|finding| !resource_of(finding).is_some_and(|r| cluster_wide.contains(&r))),
    );
    if !complete {
        // Said rather than left out, so a failed check doesn't read as clean.
        extra.push(UNCHECKED.to_owned());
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

/// Reported when some namespace couldn't be checked.
const UNCHECKED: &str = "could not check every namespace";

/// The resource a finding is about, without its API group: `deployments`
/// for both `patch deployments.apps` and `write deployments in shop`.
fn resource_of(finding: &str) -> Option<String> {
    let resource = finding.split(' ').nth(1)?;
    Some(resource.split('.').next().unwrap_or(resource).to_owned())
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

/// Whether `rule` grants any of `verbs` on `resource` in `group`, wildcards
/// included.
fn allows(rule: &ResourceRule, group: &str, resource: &str, verbs: &[&str]) -> bool {
    let any = |values: Option<&Vec<String>>, wanted: &[&str]| {
        values.is_some_and(|values| {
            values
                .iter()
                .any(|value| value == "*" || wanted.contains(&value.as_str()))
        })
    };
    any(rule.api_groups.as_ref(), &[group])
        && any(rule.resources.as_ref(), &[resource])
        && any(Some(&rule.verbs), verbs)
}

/// What can be granted in one namespace that the agent must not have:
/// writes on the namespaced types it watches, and reads on Secrets.
/// Findings name the resource without its group, so the longest, with a
/// 63-byte namespace, fits the server's 100 bytes.
fn namespaced_unwanted()
-> impl Iterator<Item = (&'static str, &'static str, &'static [&'static str])> {
    WATCHED
        .into_iter()
        .filter(|(_, resource)| *resource != "nodes")
        .map(|(group, resource)| (group, resource, &WRITES[..]))
        .chain(std::iter::once(("", "secrets", &READS[..])))
}

/// What `rules` let the agent do in `namespace` that it must not, such as
/// `write deployments in shop`, leaving out Secret reads where they are
/// expected.
fn findings_in(rules: &[ResourceRule], namespace: &str, secrets_expected: bool) -> Vec<String> {
    namespaced_unwanted()
        .filter(|(_, resource, _)| !(secrets_expected && *resource == "secrets"))
        .filter(|(group, resource, verbs)| rules.iter().any(|r| allows(r, group, resource, verbs)))
        .map(|(_, resource, _)| describe(resource, namespace))
        .collect()
}

fn describe(resource: &str, namespace: &str) -> String {
    let what = if resource == "secrets" {
        "read"
    } else {
        "write"
    };
    format!("{what} {resource} in {namespace}")
}

/// What a Role lets this agent do, namespace by namespace, and whether
/// every namespace could be checked. Asks for each namespace's rules, and
/// where the API server says its answer is incomplete, as a webhook
/// authorizer can make it, asks about each permission instead.
async fn namespace_findings(client: &kube::Client, helm: &[String]) -> (Vec<String>, bool) {
    let namespaces: Api<Namespace> = Api::all(client.clone());
    let names = match namespaces.list_metadata(&ListParams::default()).await {
        Ok(list) => list.into_iter().filter_map(|ns| ns.metadata.name),
        Err(error) => {
            tracing::warn!(
                %error,
                "could not list namespaces to check this agent's access in each; \
                 its ClusterRole needs list on namespaces"
            );
            return (Vec::new(), false);
        }
    };
    let mut found = Vec::new();
    let mut complete = true;
    for name in names {
        let secrets_expected = helm.iter().any(|h| h.trim() == name);
        match findings_in_namespace(client, &name, secrets_expected).await {
            Ok(findings) => found.extend(findings),
            Err(error) => {
                tracing::warn!(%error, namespace = name, "could not check this agent's access");
                complete = false;
            }
        }
    }
    (found, complete)
}

async fn findings_in_namespace(
    client: &kube::Client,
    namespace: &str,
    secrets_expected: bool,
) -> kube::Result<Vec<String>> {
    let rules: Api<SelfSubjectRulesReview> = Api::all(client.clone());
    let review = SelfSubjectRulesReview {
        spec: SelfSubjectRulesReviewSpec {
            namespace: Some(namespace.to_owned()),
        },
        ..SelfSubjectRulesReview::default()
    };
    match rules.create(&PostParams::default(), &review).await?.status {
        Some(status) if !status.incomplete => Ok(findings_in(
            &status.resource_rules,
            namespace,
            secrets_expected,
        )),
        _ => {
            let mut found = Vec::new();
            for (group, resource, verbs) in namespaced_unwanted() {
                if secrets_expected && resource == "secrets" {
                    continue;
                }
                for verb in verbs {
                    if allowed(client, group, resource, verb, Some(namespace)).await? {
                        found.push(describe(resource, namespace));
                        break;
                    }
                }
            }
            Ok(found)
        }
    }
}

/// Whether this agent may `verb` `resource` in `group`, in `namespace` or
/// across the cluster.
async fn allowed(
    client: &kube::Client,
    group: &str,
    resource: &str,
    verb: &str,
    namespace: Option<&str>,
) -> kube::Result<bool> {
    let reviews: Api<SelfSubjectAccessReview> = Api::all(client.clone());
    let review = SelfSubjectAccessReview {
        spec: SelfSubjectAccessReviewSpec {
            resource_attributes: Some(ResourceAttributes {
                verb: Some(verb.into()),
                group: Some(group.into()),
                resource: Some(resource.into()),
                namespace: namespace.map(Into::into),
                ..ResourceAttributes::default()
            }),
            ..SelfSubjectAccessReviewSpec::default()
        },
        ..SelfSubjectAccessReview::default()
    };
    let answer = reviews.create(&PostParams::default(), &review).await?;
    Ok(answer.status.is_some_and(|status| status.allowed))
}

/// The unwanted permissions this agent has across all namespaces.
async fn extra(client: &kube::Client) -> kube::Result<Vec<String>> {
    let mut extra = Vec::new();
    for permission in unwanted() {
        if allowed(
            client,
            permission.group,
            permission.resource,
            permission.verb,
            None,
        )
        .await?
        {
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
        let reads = |r: &ResourceRule| allows(r, "", "secrets", &READS);
        assert!(reads(&rule(&[""], &["secrets"], &["get"])));
        assert!(reads(&rule(&["*"], &["*"], &["*"])));
        assert!(reads(&rule(
            &["", "apps"],
            &["pods", "secrets"],
            &["watch"]
        )));
        assert!(!reads(&rule(&[""], &["secrets"], &["create", "delete"])));
        assert!(!reads(&rule(&[""], &["configmaps"], &["get"])));
        assert!(!reads(&rule(&["example.com"], &["secrets"], &["get"])));
    }

    #[test]
    fn a_role_is_reported_by_what_it_lets_the_agent_do_in_its_namespace() {
        let rules = [
            rule(&["apps"], &["deployments"], &["get", "patch"]),
            rule(&[""], &["secrets"], &["list"]),
            rule(
                &[""],
                &["configmaps", "services"],
                &["get", "list", "watch"],
            ),
        ];
        assert_eq!(
            findings_in(&rules, "shop", false),
            ["write deployments in shop", "read secrets in shop"]
        );
        assert_eq!(
            findings_in(&rules, "shop", true),
            ["write deployments in shop"]
        );
        let everything = [rule(&["*"], &["*"], &["*"])];
        let all = findings_in(&everything, "ns", false);
        assert_eq!(all.len(), 8);
        assert!(!all.iter().any(|f| f.contains("nodes")), "{all:?}");
        let longest = all.iter().map(String::len).max().unwrap() - 2 + 63;
        assert!(longest <= 100, "{longest}");
    }

    #[test]
    fn findings_name_their_resource_without_its_group() {
        assert_eq!(
            resource_of("patch deployments.apps").as_deref(),
            Some("deployments")
        );
        assert_eq!(
            resource_of("write deployments in shop").as_deref(),
            Some("deployments")
        );
        assert_eq!(resource_of("get secrets").as_deref(), Some("secrets"));
        assert_eq!(resource_of("nothing"), None);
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
