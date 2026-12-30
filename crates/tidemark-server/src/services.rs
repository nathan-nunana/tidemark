//! The services file: what each service depends on.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};

/// Longest name a service or dependency may have.
const MAX_NAME_BYTES: usize = 253;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Services {
    #[serde(default)]
    services: BTreeMap<String, Service>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Service {
    /// Services and AWS resources this service needs, by the names the
    /// Replay map shows.
    #[serde(default)]
    depends_on: BTreeSet<String>,
}

/// One service depending on another service or resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Link {
    pub from: String,
    pub to: String,
}

impl Services {
    pub fn load(path: &std::path::Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("could not read the services file {}", path.display()))?;
        Self::parse(&text)
            .with_context(|| format!("the services file {} is not valid", path.display()))
    }

    pub(crate) fn parse(text: &str) -> anyhow::Result<Self> {
        let services: Self = serde_norway::from_str(text)?;
        for (name, service) in &services.services {
            ensure!(
                valid_name(name),
                "a service name must be 1 to {MAX_NAME_BYTES} bytes, not blank"
            );
            for dependency in &service.depends_on {
                ensure!(
                    valid_name(dependency),
                    "{name} has a dependency that is blank or over {MAX_NAME_BYTES} bytes"
                );
                ensure!(dependency != name, "{name} depends on itself");
            }
        }
        Ok(services)
    }

    /// Every dependency, sorted by service and then by what it depends on.
    pub fn links(&self) -> Vec<Link> {
        self.services
            .iter()
            .flat_map(|(name, service)| {
                service.depends_on.iter().map(|to| Link {
                    from: name.clone(),
                    to: to.clone(),
                })
            })
            .collect()
    }
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= MAX_NAME_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(from: &str, to: &str) -> Link {
        Link {
            from: from.into(),
            to: to.into(),
        }
    }

    #[test]
    fn lists_each_dependency_as_a_link() {
        let services = Services::parse(
            "services:
  checkout:
    depends_on: [orders, orders-db, orders]
  orders:
    depends_on: [orders-db]
  inventory: {}
",
        )
        .unwrap();
        assert_eq!(
            services.links(),
            [
                link("checkout", "orders"),
                link("checkout", "orders-db"),
                link("orders", "orders-db"),
            ]
        );
    }

    #[test]
    fn refuses_mistakes() {
        for (text, why) in [
            (
                "services:\n  web:\n    depends_on: [web]\n",
                "depends on itself",
            ),
            ("services:\n  web:\n    depends_on: ['  ']\n", "blank"),
            ("services:\n  web:\n    needs: [db]\n", "unknown field"),
            ("service:\n  web: {}\n", "unknown field"),
        ] {
            let err = format!("{:#}", Services::parse(text).unwrap_err());
            assert!(err.contains(why), "{text}: {err}");
        }
        assert!(Services::parse("{}").unwrap().links().is_empty());
    }
}
