//! Each cluster's agent with an ingest token of its own, so a token taken
//! from one cluster can't write changes, actors, heartbeats or health for
//! another. The file lists each token's SHA-256, never the token.

use std::{collections::HashMap, sync::Arc};

use anyhow::{Context, ensure};
use serde::Deserialize;

/// Kubernetes names are at most 253 bytes; a cluster name is no longer.
const MAX_CLUSTER_BYTES: usize = 253;

#[derive(Debug, Default)]
pub struct ClusterTokens {
    /// Token SHA-256, lowercase hex, to the cluster it may write for.
    by_hash: HashMap<String, Arc<str>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    clusters: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    token_sha256: String,
}

impl ClusterTokens {
    pub fn load(path: &std::path::Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| {
            format!("could not read the cluster tokens file {}", path.display())
        })?;
        Self::parse(&text)
            .with_context(|| format!("the cluster tokens file {} is not valid", path.display()))
    }

    pub(crate) fn parse(text: &str) -> anyhow::Result<Self> {
        let file: File = serde_norway::from_str(text)?;
        let mut by_hash = HashMap::new();
        let mut names = std::collections::HashSet::new();
        for entry in file.clusters {
            let name = entry.name;
            ensure!(
                !name.trim().is_empty() && name.len() <= MAX_CLUSTER_BYTES,
                "a cluster name must be 1 to {MAX_CLUSTER_BYTES} bytes, not blank"
            );
            ensure!(
                entry.token_sha256.len() == 64
                    && entry.token_sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                "cluster {name}: token_sha256 must be 64 hex digits, the SHA-256 of its token"
            );
            ensure!(names.insert(name.clone()), "cluster {name} is listed twice");
            let hash = entry.token_sha256.to_ascii_lowercase();
            ensure!(
                !by_hash.contains_key(&hash),
                "cluster {name} shares its token with another cluster; give each its own"
            );
            by_hash.insert(hash, name.into());
        }
        Ok(Self { by_hash })
    }

    /// The cluster `token` may write for, if it is one of the listed tokens.
    pub fn cluster(&self, token: &str) -> Option<Arc<str>> {
        self.by_hash.get(&crate::auth::token_hash(token)).cloned()
    }

    pub fn is_empty(&self) -> bool {
        self.by_hash.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Any 64 hex digits will do where no token needs to match.
    const DEV_HASH: &str = "3f2b2c3e4a1a7b5c9a4d8d1f0e6b7c2a9e8d7c6b5a4f3e2d1c0b9a8f7e6d5c4b";

    #[test]
    fn maps_each_token_to_its_cluster() {
        let hash = crate::auth::token_hash("dev-token");
        let tokens = ClusterTokens::parse(&format!(
            "clusters:\n  - {{name: dev, token_sha256: {}}}\n",
            hash.to_ascii_uppercase()
        ))
        .unwrap();
        assert_eq!(tokens.cluster("dev-token").as_deref(), Some("dev"));
        assert_eq!(tokens.cluster("prod-token"), None);
    }

    #[test]
    fn refuses_a_shared_token_a_repeated_name_or_a_bad_hash() {
        let entry =
            |name: &str, hash: &str| format!("  - {{name: {name}, token_sha256: {hash}}}\n");
        let shared = format!(
            "clusters:\n{}{}",
            entry("a", DEV_HASH),
            entry("b", DEV_HASH)
        );
        let err = ClusterTokens::parse(&shared).unwrap_err().to_string();
        assert!(err.contains("give each its own"), "{err}");
        let other = "0".repeat(64);
        let twice = format!("clusters:\n{}{}", entry("a", DEV_HASH), entry("a", &other));
        let err = ClusterTokens::parse(&twice).unwrap_err().to_string();
        assert!(err.contains("listed twice"), "{err}");
        let short = format!("clusters:\n{}", entry("a", "abc"));
        let err = ClusterTokens::parse(&short).unwrap_err().to_string();
        assert!(err.contains("64 hex digits"), "{err}");
        assert!(ClusterTokens::parse("clusters: []\ntoken: x\n").is_err());
    }
}
