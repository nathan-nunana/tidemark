//! Who may send what. Each cluster's agent, each CI job that posts Terraform
//! applies and each GitLab webhook has a token or secret of its own, bound to
//! the cluster, AWS accounts or GitLab paths it may write for, so one taken
//! from one team can't write another team's record. The file lists each
//! token's SHA-256, never the token.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
};

use anyhow::{Context, ensure};
use serde::Deserialize;

/// Kubernetes names are at most 253 bytes; a cluster name is no longer.
const MAX_CLUSTER_BYTES: usize = 253;

#[derive(Debug, Default)]
pub struct Senders {
    /// Token SHA-256, lowercase hex, to the cluster it may write for.
    clusters: HashMap<String, Arc<str>>,
    terraform: HashMap<String, Bound>,
    gitlab: HashMap<String, Bound>,
}

/// A CI job or webhook, and what it may write for: AWS accounts for
/// Terraform, group or project paths for GitLab.
#[derive(Clone, Debug)]
pub struct Bound {
    pub name: Arc<str>,
    pub allowed: Arc<BTreeSet<String>>,
    /// For Terraform, the GitLab paths whose pipelines its applies may join;
    /// empty otherwise.
    pub pipelines: Arc<BTreeSet<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    clusters: Vec<ClusterEntry>,
    #[serde(default)]
    terraform: Vec<TerraformEntry>,
    #[serde(default)]
    gitlab: Vec<GitlabEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClusterEntry {
    name: String,
    token_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TerraformEntry {
    name: String,
    token_sha256: String,
    aws_accounts: BTreeSet<String>,
    #[serde(default)]
    gitlab_paths: BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GitlabEntry {
    name: String,
    secret_sha256: String,
    paths: BTreeSet<String>,
}

/// Hashes seen so far in the file, so no token is listed twice.
struct Hashes(HashSet<String>);

impl Hashes {
    fn take(&mut self, what: &str, hash: &str) -> anyhow::Result<String> {
        ensure!(
            hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "{what}: the hash must be 64 hex digits, the SHA-256 of its token"
        );
        let hash = hash.to_ascii_lowercase();
        ensure!(
            self.0.insert(hash.clone()),
            "{what} shares its token with another sender; give each its own"
        );
        Ok(hash)
    }
}

fn checked_name(kind: &str, name: &str, names: &mut HashSet<String>) -> anyhow::Result<()> {
    ensure!(
        !name.trim().is_empty() && name.len() <= MAX_CLUSTER_BYTES,
        "a {kind} name must be 1 to {MAX_CLUSTER_BYTES} bytes, not blank"
    );
    ensure!(
        names.insert(name.to_owned()),
        "{kind} {name} is listed twice"
    );
    Ok(())
}

impl Senders {
    pub fn load(path: &std::path::Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("could not read the senders file {}", path.display()))?;
        Self::parse(&text)
            .with_context(|| format!("the senders file {} is not valid", path.display()))
    }

    pub(crate) fn parse(text: &str) -> anyhow::Result<Self> {
        let file: File = serde_norway::from_str(text)?;
        let mut hashes = Hashes(HashSet::new());
        let mut senders = Self::default();
        let mut names = HashSet::new();
        for entry in file.clusters {
            checked_name("cluster", &entry.name, &mut names)?;
            let what = format!("cluster {}", entry.name);
            let hash = hashes.take(&what, &entry.token_sha256)?;
            senders.clusters.insert(hash, entry.name.into());
        }
        let mut names = HashSet::new();
        for entry in file.terraform {
            checked_name("Terraform sender", &entry.name, &mut names)?;
            let what = format!("Terraform sender {}", entry.name);
            ensure!(
                !entry.aws_accounts.is_empty(),
                "{what} lists no aws_accounts"
            );
            for account in &entry.aws_accounts {
                ensure!(
                    account.len() == 12 && account.bytes().all(|b| b.is_ascii_digit()),
                    "{what}: AWS account {account} is not 12 digits; quote it so YAML keeps \
                     leading zeros"
                );
            }
            check_paths(&what, &entry.gitlab_paths)?;
            let hash = hashes.take(&what, &entry.token_sha256)?;
            let mut sender = bound(entry.name, entry.aws_accounts);
            sender.pipelines = Arc::new(lowercase(entry.gitlab_paths));
            senders.terraform.insert(hash, sender);
        }
        let mut names = HashSet::new();
        for entry in file.gitlab {
            checked_name("GitLab sender", &entry.name, &mut names)?;
            let what = format!("GitLab sender {}", entry.name);
            ensure!(!entry.paths.is_empty(), "{what} lists no paths");
            check_paths(&what, &entry.paths)?;
            let hash = hashes.take(&what, &entry.secret_sha256)?;
            // GitLab paths are case-insensitive.
            senders
                .gitlab
                .insert(hash, bound(entry.name, lowercase(entry.paths)));
        }
        Ok(senders)
    }

    /// The cluster `token` may write for, if it is a listed agent token.
    pub fn cluster(&self, token: &str) -> Option<Arc<str>> {
        self.clusters.get(&crate::auth::token_hash(token)).cloned()
    }

    /// The CI job `token` belongs to, if it is a listed Terraform token.
    pub fn terraform(&self, token: &str) -> Option<Bound> {
        self.terraform.get(&crate::auth::token_hash(token)).cloned()
    }

    /// The GitLab hook `secret` belongs to, if it is a listed secret.
    pub fn gitlab(&self, secret: &str) -> Option<Bound> {
        self.gitlab.get(&crate::auth::token_hash(secret)).cloned()
    }

    pub fn has_clusters(&self) -> bool {
        !self.clusters.is_empty()
    }

    pub fn has_terraform(&self) -> bool {
        !self.terraform.is_empty()
    }

    pub fn has_gitlab(&self) -> bool {
        !self.gitlab.is_empty()
    }

    pub fn is_empty(&self) -> bool {
        !(self.has_clusters() || self.has_terraform() || self.has_gitlab())
    }
}

fn bound(name: String, allowed: BTreeSet<String>) -> Bound {
    Bound {
        name: name.into(),
        allowed: Arc::new(allowed),
        pipelines: Arc::default(),
    }
}

fn lowercase(paths: BTreeSet<String>) -> BTreeSet<String> {
    paths.into_iter().map(|p| p.to_ascii_lowercase()).collect()
}

fn check_paths(what: &str, paths: &BTreeSet<String>) -> anyhow::Result<()> {
    for path in paths {
        ensure!(
            !path.trim().is_empty() && !path.starts_with('/') && !path.ends_with('/'),
            "{what}: path {path:?} must be a group or project path such as payments/api"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Any 64 hex digits will do where no token needs to match.
    const DEV_HASH: &str = "3f2b2c3e4a1a7b5c9a4d8d1f0e6b7c2a9e8d7c6b5a4f3e2d1c0b9a8f7e6d5c4b";

    #[test]
    fn maps_each_token_to_what_it_writes_for() {
        let hash = crate::auth::token_hash;
        let senders = Senders::parse(&format!(
            "clusters:\n  - {{name: dev, token_sha256: {}}}\n\
             terraform:\n  - {{name: pay-ci, token_sha256: {}, aws_accounts: ['011122223333']}}\n\
             gitlab:\n  - {{name: pay, secret_sha256: {}, paths: [payments]}}\n",
            hash("dev-token").to_ascii_uppercase(),
            hash("tf-token"),
            hash("hook-secret"),
        ))
        .unwrap();
        assert_eq!(senders.cluster("dev-token").as_deref(), Some("dev"));
        assert_eq!(senders.cluster("tf-token"), None);
        let ci = senders.terraform("tf-token").unwrap();
        assert_eq!(&*ci.name, "pay-ci");
        assert!(ci.allowed.contains("011122223333"));
        assert_eq!(&*senders.gitlab("hook-secret").unwrap().name, "pay");
        assert!(senders.gitlab("dev-token").is_none());
    }

    #[test]
    fn the_example_file_is_valid() {
        let text = include_str!("../../../deploy/senders.example.yaml");
        let senders = Senders::parse(text).unwrap();
        assert!(senders.has_clusters() && senders.has_terraform() && senders.has_gitlab());
    }

    #[test]
    fn refuses_a_shared_token_a_repeated_name_or_a_bad_entry() {
        let refused = |text: &str| Senders::parse(text).unwrap_err().to_string();
        let entry =
            |name: &str, hash: &str| format!("  - {{name: {name}, token_sha256: {hash}}}\n");
        let shared = format!(
            "clusters:\n{}terraform:\n  - {{name: ci, token_sha256: {DEV_HASH}, \
             aws_accounts: ['111122223333']}}\n",
            entry("a", DEV_HASH),
        );
        assert!(refused(&shared).contains("give each its own"));
        let other = "0".repeat(64);
        let twice = format!("clusters:\n{}{}", entry("a", DEV_HASH), entry("a", &other));
        assert!(refused(&twice).contains("listed twice"));
        let short = format!("clusters:\n{}", entry("a", "abc"));
        assert!(refused(&short).contains("64 hex digits"));
        let no_accounts =
            format!("terraform:\n  - {{name: ci, token_sha256: {DEV_HASH}, aws_accounts: []}}\n");
        assert!(refused(&no_accounts).contains("lists no aws_accounts"));
        let bad_path =
            format!("gitlab:\n  - {{name: g, secret_sha256: {DEV_HASH}, paths: [pay/]}}\n");
        assert!(refused(&bad_path).contains("group or project path"));
        assert!(Senders::parse("clusters: []\ntoken: x\n").is_err());
    }
}
