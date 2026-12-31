//! Asks the API server, at startup, whether this agent can do more than it
//! needs: write to the types it watches, or read Secrets. The agent never
//! uses such permissions, but a stolen token could.

use std::fmt;

use k8s_openapi::api::authorization::v1::{
    ResourceAttributes, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec,
};
use kube::{Api, api::PostParams};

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
pub async fn check(client: &kube::Client) -> Option<Vec<String>> {
    match extra(client).await {
        Ok(extra) => {
            if !extra.is_empty() {
                tracing::warn!(
                    permissions = ?extra,
                    "this agent can do more than read what it watches; \
                     remove these permissions from its service account"
                );
            }
            Some(extra)
        }
        Err(error) => {
            tracing::warn!(%error, "could not check this agent's permissions");
            None
        }
    }
}

/// The unwanted permissions this agent has across all namespaces. A Role
/// that grants more in one namespace only is not caught.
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
    use super::unwanted;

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
