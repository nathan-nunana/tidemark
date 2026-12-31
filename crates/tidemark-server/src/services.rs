//! The services file: what each service depends on, and which workloads and
//! AWS resources without a label or tag belong to it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use tidemark_core::ChangeEvent;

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
    /// Workload names, AWS resource names and ARNs that make up this service
    /// when they carry no label or tag naming it.
    #[serde(default)]
    resources: BTreeSet<String>,
    /// The app this service is part of, which groups the Replay map. It wins
    /// over a workload's `app.kubernetes.io/part-of` label.
    #[serde(default)]
    project: Option<String>,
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
        let mut owners = BTreeMap::new();
        for (name, service) in &services.services {
            for resource in &service.resources {
                ensure!(
                    valid_name(resource),
                    "{name} has a resource that is blank or over {MAX_NAME_BYTES} bytes"
                );
                if let Some(other) = owners.insert(resource, name) {
                    anyhow::bail!("{resource} is a resource of both {other} and {name}");
                }
            }
            ensure!(
                valid_name(name),
                "a service name must be 1 to {MAX_NAME_BYTES} bytes, not blank"
            );
            if let Some(project) = &service.project {
                ensure!(
                    valid_name(project),
                    "{name} has a project that is blank or over {MAX_NAME_BYTES} bytes"
                );
            }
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

    /// A file with only these dependencies, as `(service, what it depends on)`.
    pub fn from_links<'a>(links: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut services = BTreeMap::<String, Service>::new();
        for (from, to) in links {
            services
                .entry(from.to_owned())
                .or_insert_with(|| Service {
                    depends_on: BTreeSet::new(),
                    resources: BTreeSet::new(),
                    project: None,
                })
                .depends_on
                .insert(to.to_owned());
        }
        Self { services }
    }

    /// The service a change belongs to: the one its source names, else the
    /// one whose resources list its target's name or ARN.
    pub fn service_of<'a>(&'a self, change: &'a ChangeEvent) -> Option<&'a str> {
        if let Some(service) = &change.service {
            return Some(service);
        }
        let names = [&change.target.name, &change.target.arn];
        self.services
            .iter()
            .find(|(_, service)| {
                names
                    .iter()
                    .filter_map(|name| name.as_ref())
                    .any(|name| service.resources.contains(name))
            })
            .map(|(name, _)| name.as_str())
    }

    /// How `from` depends on `to`, directly or through other entries: the
    /// names after `from`, ending with `to`. The shortest way is given.
    pub fn dependency_path(&self, from: &str, to: &str) -> Option<Vec<String>> {
        let mut came_from = BTreeMap::<&str, &str>::new();
        let mut queue = VecDeque::from([from]);
        while let Some(name) = queue.pop_front() {
            if name == to && name != from {
                let mut path = vec![to.to_owned()];
                let mut at = to;
                while let Some(&previous) = came_from.get(at) {
                    if previous == from {
                        break;
                    }
                    path.push(previous.to_owned());
                    at = previous;
                }
                path.reverse();
                return Some(path);
            }
            for next in self
                .services
                .get(name)
                .into_iter()
                .flat_map(|s| &s.depends_on)
            {
                if next != from && !came_from.contains_key(next.as_str()) {
                    came_from.insert(next, name);
                    queue.push_back(next);
                }
            }
        }
        None
    }

    /// The app each service names, by service.
    pub fn projects(&self) -> BTreeMap<String, String> {
        self.services
            .iter()
            .filter_map(|(name, service)| Some((name.clone(), service.project.clone()?)))
            .collect()
    }

    /// The service each listed resource belongs to, by resource.
    pub fn resources(&self) -> BTreeMap<String, String> {
        self.services
            .iter()
            .flat_map(|(name, service)| {
                service
                    .resources
                    .iter()
                    .map(|resource| (resource.clone(), name.clone()))
            })
            .collect()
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
    fn names_the_app_each_service_is_part_of() {
        let services = Services::parse(
            "services:
  checkout:
    project: storefront
    depends_on: [orders-db]
  orders-db: {}
",
        )
        .unwrap();
        assert_eq!(
            services.projects(),
            BTreeMap::from([("checkout".into(), "storefront".into())])
        );
        assert!(Services::parse("services:\n  checkout:\n    project: ' '\n").is_err());
    }

    #[test]
    fn maps_unlabelled_changes_and_follows_dependencies() {
        use tidemark_core::{Kind, Risk, Source, Target};
        let services = Services::parse(
            "services:
  checkout:
    depends_on: [orders]
  orders:
    depends_on: [orders-db]
  orders-db:
    depends_on: [orders-db-sg]
    resources: [orders-db-primary, 'arn:aws:rds:eu-west-1:111122223333:db:orders']
",
        )
        .unwrap();
        let change = |service: Option<&str>, name: Option<&str>, arn: Option<&str>| ChangeEvent {
            id: ulid::Ulid::nil(),
            occurred_at: time::OffsetDateTime::UNIX_EPOCH,
            observed_at: time::OffsetDateTime::UNIX_EPOCH,
            source: Source::Cloudtrail,
            kind: Kind::Infra,
            action: "update".into(),
            actor: "unknown".into(),
            target: Target {
                name: name.map(Into::into),
                arn: arn.map(Into::into),
                ..Target::default()
            },
            service: service.map(Into::into),
            summary: String::new(),
            diff: None,
            risk: Risk::try_from(50).unwrap(),
            links: vec![],
            raw_ref: String::new(),
            revisions: vec![],
            found_late: false,
            change_set_id: ulid::Ulid::nil(),
        };
        let labelled = change(Some("search"), Some("orders-db-primary"), None);
        assert_eq!(
            services.service_of(&labelled),
            Some("search"),
            "a label wins"
        );
        let by_name = change(None, Some("orders-db-primary"), None);
        assert_eq!(services.service_of(&by_name), Some("orders-db"));
        let by_arn = change(
            None,
            Some("orders"),
            Some("arn:aws:rds:eu-west-1:111122223333:db:orders"),
        );
        assert_eq!(services.service_of(&by_arn), Some("orders-db"));
        assert_eq!(services.service_of(&change(None, Some("x"), None)), None);

        assert_eq!(
            services.dependency_path("checkout", "orders-db-sg"),
            Some(vec![
                "orders".into(),
                "orders-db".into(),
                "orders-db-sg".into()
            ])
        );
        assert_eq!(
            services.dependency_path("checkout", "orders"),
            Some(vec!["orders".into()])
        );
        assert_eq!(services.dependency_path("orders", "checkout"), None);
        assert_eq!(services.dependency_path("checkout", "checkout"), None);
    }

    #[test]
    fn the_example_file_is_valid() {
        let example =
            Services::parse(include_str!("../../../deploy/services.example.yaml")).unwrap();
        assert!(!example.links().is_empty());
    }

    #[test]
    fn a_cycle_ends() {
        let services = Services::from_links([("a", "b"), ("b", "a")]);
        assert_eq!(services.dependency_path("a", "c"), None);
        assert_eq!(services.dependency_path("a", "b"), Some(vec!["b".into()]));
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
            (
                "services:\n  a:\n    resources: [x]\n  b:\n    resources: [x]\n",
                "x is a resource of both a and b",
            ),
        ] {
            let err = format!("{:#}", Services::parse(text).unwrap_err());
            assert!(err.contains(why), "{text}: {err}");
        }
        assert!(Services::parse("{}").unwrap().links().is_empty());
    }
}
